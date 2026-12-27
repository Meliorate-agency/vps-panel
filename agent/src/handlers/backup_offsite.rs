use super::backup_schedule::{self, load, update};
use super::backups::{self, Env};
use crate::config::Config;
use crate::db::PanelDb;
use crate::error::{AgentError, AgentResult};
use crate::exec::{self, Ended};
use crate::ipc::OkResponse;
use crate::state::AppState;
use axum::{extract::State, Json};
use chrono::{DateTime, Duration as Span, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

const FILE: &str = "/etc/vps-panel/backup-offsite.json";
const CACHE: &str = "/var/cache/vps-panel-backup-copy";
const STATE_KEY: &str = "backups.copy";
const PROBLEM_KEY: &str = "backup.offsite";
const TICK: Duration = Duration::from_secs(20);
const CONNECT_LIMIT: Duration = Duration::from_secs(50);
const COPY_LIMIT: Duration = Duration::from_secs(7 * 24 * 3600);
const RETRY_MINUTES: &[i64] = &[10, 60, 360, 1440];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Place {
    address: String,
    bucket: String,
    folder: String,
    #[serde(default)]
    region: String,
    access_key: String,
    secret_key: String,
}

impl Place {
    fn repository(&self) -> String {
        format!("s3:{}/{}/{}", self.address, self.bucket, self.folder)
    }

    fn env(&self, password: &str) -> Env {
        let mut env = vec![
            ("RESTIC_REPOSITORY", self.repository()),
            ("RESTIC_PASSWORD", password.to_string()),
            ("RESTIC_FROM_PASSWORD", password.to_string()),
            ("RESTIC_CACHE_DIR", CACHE.to_string()),
            ("AWS_ACCESS_KEY_ID", self.access_key.clone()),
            ("AWS_SECRET_ACCESS_KEY", self.secret_key.clone()),
        ];
        if !self.region.is_empty() {
            env.push(("AWS_DEFAULT_REGION", self.region.clone()));
        }
        env
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CopyState {
    pending: bool,
    retries: usize,
    retry_at: Option<DateTime<Utc>>,
    copied_at: Option<DateTime<Utc>>,
    backup_at: Option<DateTime<Utc>>,
    error: Option<String>,
    error_at: Option<DateTime<Utc>>,
}

impl CopyState {
    fn due(&self, now: DateTime<Utc>) -> bool {
        self.pending && self.retry_at.is_none_or(|t| t <= now)
    }

    fn copied(&mut self, backup_at: DateTime<Utc>, now: DateTime<Utc>) {
        *self = CopyState { copied_at: Some(now), backup_at: Some(backup_at), ..Default::default() };
    }

    fn failed(&mut self, why: &str, now: DateTime<Utc>) {
        let minutes = RETRY_MINUTES[self.retries.min(RETRY_MINUTES.len() - 1)];
        self.retries += 1;
        self.retry_at = Some(now + Span::minutes(minutes));
        self.error = Some(why.to_string());
        self.error_at = Some(now);
    }
}

#[derive(Serialize)]
pub struct View {
    available: bool,
    enabled: bool,
    address: String,
    bucket: String,
    folder: String,
    region: String,
    copying: bool,
    waiting: bool,
    copied_at: Option<DateTime<Utc>>,
    backup_at: Option<DateTime<Utc>>,
    error: Option<String>,
    error_at: Option<DateTime<Utc>>,
    retry_at: Option<DateTime<Utc>>,
}

static COPYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

async fn read_place(file: &Path) -> Option<Place> {
    serde_json::from_slice(&tokio::fs::read(file).await.ok()?).ok()
}

pub async fn view(cfg: &Config, db: &PanelDb) -> View {
    let place = read_place(Path::new(FILE)).await;
    let enabled = place.is_some();
    let st: CopyState = if enabled { load(db, STATE_KEY) } else { CopyState::default() };
    let (address, bucket, folder, region) = match place {
        Some(p) => (p.address, p.bucket, p.folder, p.region),
        None => (String::new(), String::new(), suggested_folder(&cfg.panel_host), String::new()),
    };
    View {
        available: backups::local_repository(&cfg.restic_repository).is_some(),
        enabled,
        address,
        bucket,
        folder,
        region,
        copying: enabled && COPYING.load(std::sync::atomic::Ordering::Relaxed),
        waiting: st.pending,
        copied_at: st.copied_at,
        backup_at: st.backup_at,
        error: st.error,
        error_at: st.error_at,
        retry_at: st.retry_at,
    }
}

fn suggested_folder(host: &str) -> String {
    let name: String =
        host.trim().to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
    if name.is_empty() { "server-backups".into() } else { name }
}

#[derive(Deserialize)]
pub struct Wanted {
    enabled: bool,
    #[serde(default)]
    address: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    access_key: String,
    #[serde(default)]
    secret_key: String,
}

fn invalid(why: &str) -> AgentError {
    AgentError::Invalid(why.into())
}

fn clean_address(text: &str) -> AgentResult<String> {
    const WRONG: &str = "enter the address of the storage, like https://s3.example.com, without a path";
    let text = text.trim();
    if text.starts_with("http://") {
        return Err(invalid("the address has to start with https://"));
    }
    let full = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
    let url = url::Url::parse(&full).map_err(|_| invalid(WRONG))?;
    let plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    match url.host_str() {
        Some(host) if plain => Ok(match url.port() {
            Some(port) => format!("https://{host}:{port}"),
            None => format!("https://{host}"),
        }),
        _ => Err(invalid(WRONG)),
    }
}

fn place_from(w: Wanted, saved: Option<&Place>) -> AgentResult<Place> {
    let name = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    let address = clean_address(&w.address)?;
    let bucket = w.bucket.trim().to_string();
    if !name(&bucket) || !(3..=63).contains(&bucket.len()) || bucket.contains("..") {
        return Err(invalid("enter the name of the bucket"));
    }
    let folder = w.folder.trim().trim_matches('/').to_string();
    if folder.len() > 200 || !folder.split('/').all(|part| name(part) && part != "." && part != "..") {
        return Err(invalid("the folder may have letters, digits, dots, dashes and underscores"));
    }
    let region = w.region.trim().to_string();
    if !region.is_empty() && (!name(&region) || region.len() > 60) {
        return Err(invalid("the region may have letters, digits and dashes"));
    }
    let key = |typed: &str, kept: Option<&String>, what: &str| -> AgentResult<String> {
        let typed = typed.trim();
        let key = if typed.is_empty() { kept.cloned().unwrap_or_default() } else { typed.to_string() };
        if key.is_empty() || key.len() > 300 || !key.chars().all(|c| c.is_ascii_graphic()) {
            return Err(AgentError::Invalid(format!("enter the {what}")));
        }
        Ok(key)
    };
    let kept = saved.filter(|p| p.address == address);
    Ok(Place {
        access_key: key(&w.access_key, kept.map(|p| &p.access_key), "access key")?,
        secret_key: key(&w.secret_key, kept.map(|p| &p.secret_key), "secret key")?,
        address,
        bucket,
        folder,
        region,
    })
}

async fn restic(args: &[&str], env: &Env, limit: Duration) -> Result<(), String> {
    let mut said = String::new();
    let ended = exec::run_streaming_limited("restic", args.iter().copied(), env.clone(), limit, |line| {
        if said.len() < 16 * 1024 {
            said.push_str(line);
            said.push('\n');
        }
    })
    .await;
    match ended {
        Ok(Ended::Exited(0)) => Ok(()),
        Ok(Ended::Exited(_)) => Err(said),
        Ok(Ended::TimedOut) => Err(format!("{said}timeout")),
        Err(e) => Err(e.to_string()),
    }
}

fn nothing_there(said: &str) -> bool {
    let said = said.to_lowercase();
    said.contains("unable to open config file") && said.contains("key does not exist")
}

fn plain_reason(said: &str) -> &'static str {
    let said = said.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| said.contains(w));
    if any(&["wrong password or no key found"]) {
        "This folder already holds backups with another backup password. Choose another folder."
    } else if any(&["bucket does not exist", "nosuchbucket"]) {
        "There is no bucket with this name at this address."
    } else if any(&["region", "authorizationheadermalformed"]) {
        "The storage expects another region. Enter the region your provider shows for this bucket."
    } else if any(&["access key", "accesskey", "signature", "access denied", "accessdenied", "forbidden", "not authorized"]) {
        "The storage refused the keys: one of them is wrong, or they may not read, write and delete in this bucket."
    } else if any(&["no such host", "server misbehaving"]) {
        "There is no server at this address."
    } else if any(&["x509", "certificate"]) {
        "The storage has no valid certificate for this address."
    } else if any(&["no space", "quota", "insufficient storage", "storage limit"]) {
        "The storage is full."
    } else if any(&["timeout", "connection refused", "connection reset", "no route to host", "network is unreachable", "eof"]) {
        "The storage did not answer."
    } else {
        "The storage could not be used."
    }
}

async fn connect(cfg: &Config, place: &Place, limit: Duration) -> Result<(), String> {
    let env = place.env(&cfg.restic_password);
    match restic(&["cat", "config", "--no-lock"], &env, limit).await {
        Ok(()) => return Ok(()),
        Err(said) if nothing_there(&said) => {}
        Err(said) => return Err(said),
    }
    backups::ensure_repo(cfg).await.map_err(|e| e.to_string())?;
    restic(&["init", "--from-repo", &cfg.restic_repository, "--copy-chunker-params"], &env, limit).await
}

async fn check(state: &AppState, place: &Place) -> AgentResult<()> {
    if local_backups_are_needed(state) {
        return Err(AgentError::Conflict("a backup or restore is running; try again when it has finished".into()));
    }
    let cfg = &state.config;
    let tried = tokio::time::timeout(CONNECT_LIMIT + Duration::from_secs(5), connect(cfg, place, CONNECT_LIMIT)).await;
    tried.unwrap_or_else(|_| Err("timeout".into())).map_err(|said| {
        tracing::warn!(said = %said.trim(), "the storage for backup copies could not be used");
        invalid(plain_reason(&said))
    })
}

fn only_with_local_backups(cfg: &Config) -> AgentResult<()> {
    if backups::local_repository(&cfg.restic_repository).is_none() {
        return Err(AgentError::Conflict("the backups of this server are already kept outside it".into()));
    }
    Ok(())
}

pub async fn test(State(state): State<AppState>, Json(w): Json<Wanted>) -> AgentResult<Json<OkResponse>> {
    only_with_local_backups(&state.config)?;
    let place = place_from(w, read_place(Path::new(FILE)).await.as_ref())?;
    check(&state, &place).await?;
    Ok(Json(OkResponse { ok: true }))
}

pub async fn save(State(state): State<AppState>, Json(w): Json<Wanted>) -> AgentResult<Json<OkResponse>> {
    let file = Path::new(FILE);
    let db = &state.panel_db;
    if !w.enabled {
        crate::fs_atomic::remove_if_exists(file).await?;
        update(db, STATE_KEY, |st: &mut CopyState| *st = CopyState::default())?;
        crate::notify::resolved(db, PROBLEM_KEY);
        return Ok(Json(OkResponse { ok: true }));
    }
    only_with_local_backups(&state.config)?;
    let saved = read_place(file).await;
    let place = place_from(w, saved.as_ref())?;
    check(&state, &place).await?;
    let text = serde_json::to_vec(&place).map_err(|e| AgentError::Other(e.into()))?;
    crate::fs_atomic::write(file, &text, 0o600).await?;
    let same_place = saved.is_some_and(|p| p.repository() == place.repository());
    update(db, STATE_KEY, |st: &mut CopyState| {
        if !same_place {
            *st = CopyState::default();
        }
        st.pending = true;
        st.retry_at = None;
    })?;
    Ok(Json(OkResponse { ok: true }))
}

#[derive(Serialize)]
pub struct Password {
    password: String,
    repository: Option<String>,
    region: String,
}

pub async fn password(State(state): State<AppState>) -> Json<Password> {
    let place = read_place(Path::new(FILE)).await;
    Json(Password {
        password: state.config.restic_password.clone(),
        repository: place.as_ref().map(Place::repository),
        region: place.map(|p| p.region).unwrap_or_default(),
    })
}

pub fn wanted(db: &PanelDb) {
    if Path::new(FILE).exists() {
        let _ = update(db, STATE_KEY, |st: &mut CopyState| {
            st.pending = true;
            st.retries = 0;
            st.retry_at = None;
        });
    }
}

pub async fn copy_loop(state: AppState) {
    loop {
        tokio::time::sleep(TICK).await;
        if !load::<CopyState>(&state.panel_db, STATE_KEY).due(Utc::now()) || local_backups_are_needed(&state) {
            continue;
        }
        let Some(place) = read_place(Path::new(FILE)).await else { continue };
        COPYING.store(true, std::sync::atomic::Ordering::Relaxed);
        let done = copy_unless_needed(&state, &place).await;
        COPYING.store(false, std::sync::atomic::Ordering::Relaxed);
        if read_place(Path::new(FILE)).await.is_some_and(|now| now == place) {
            finish(&state.panel_db, done);
        }
    }
}

enum Done {
    Copied(DateTime<Utc>),
    NothingToCopy,
    Paused,
    Failed(String),
}

fn finish(db: &PanelDb, done: Done) {
    let now = Utc::now();
    let saved = match done {
        Done::Paused => return,
        Done::Copied(backup_at) => {
            crate::notify::resolved(db, PROBLEM_KEY);
            update(db, STATE_KEY, |st: &mut CopyState| st.copied(backup_at, now))
        }
        Done::NothingToCopy => update(db, STATE_KEY, |st: &mut CopyState| st.pending = false),
        Done::Failed(said) => {
            tracing::warn!(said = %said.trim(), "the backup was not copied outside the server");
            let why = plain_reason(&said);
            crate::notify::backup_not_copied(db, PROBLEM_KEY, why);
            update(db, STATE_KEY, |st: &mut CopyState| st.failed(why, now))
        }
    };
    if let Err(e) = saved {
        tracing::warn!(error = %e, "could not save the state of the backup copy");
    }
}

fn local_backups_are_needed(state: &AppState) -> bool {
    ["backups.", "snapshots.", super::server_reset::TASK_KIND].iter().any(|kind| state.tasks.any_live_with_prefix(kind))
}

async fn copy_unless_needed(state: &AppState, place: &Place) -> Done {
    let _alone = backups::REPOSITORY.lock().await;
    let keep = backups::retention(&backup_schedule::schedule(&state.panel_db));
    let needed = async {
        while !local_backups_are_needed(state) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let done = tokio::select! {
        done = copy_newest(&state.config, place, &keep) => match done {
            Ok(Some(backup_at)) => return Done::Copied(backup_at),
            Ok(None) => return Done::NothingToCopy,
            Err(said) => return Done::Failed(said),
        },
        _ = needed => Done::Paused,
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    done
}

async fn copy_newest(cfg: &Config, place: &Place, keep: &[String]) -> Result<Option<DateTime<Utc>>, String> {
    backups::ensure_repo(cfg).await.map_err(|e| e.to_string())?;
    let list = exec::run_envs("restic", ["snapshots", "--json"], backups::repo_env_from_cfg(cfg))
        .await
        .map_err(|e| e.to_string())?;
    let Some((id, backup_at)) = backups::newest_complete(&list.stdout) else {
        return Ok(None);
    };
    connect(cfg, place, CONNECT_LIMIT).await?;
    let env = place.env(&cfg.restic_password);
    restic(&["unlock"], &env, COPY_LIMIT).await?;
    restic(&["copy", "--from-repo", &cfg.restic_repository, &id], &env, COPY_LIMIT).await?;
    let forget = backups::prune_args(true, keep).unwrap_or_default();
    let forget: Vec<&str> = forget.iter().map(String::as_str).chain(["--cleanup-cache"]).collect();
    restic(&forget, &env, COPY_LIMIT).await?;
    Ok(Some(backup_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(address: &str, bucket: &str, folder: &str) -> Wanted {
        Wanted {
            enabled: true,
            address: address.into(),
            bucket: bucket.into(),
            folder: folder.into(),
            region: String::new(),
            access_key: "AKIAEXAMPLE".into(),
            secret_key: "secret/with+signs".into(),
        }
    }

    #[test]
    fn the_address_has_to_be_https_and_without_a_path() {
        for (text, want) in [
            ("s3.example.com", "https://s3.example.com"),
            (" https://S3.example.com/ ", "https://s3.example.com"),
            ("https://minio.example.com:9000", "https://minio.example.com:9000"),
        ] {
            assert_eq!(clean_address(text).unwrap(), want);
        }
        for bad in ["", "http://s3.example.com", "ftp://x", "https://u:p@s3.example.com", "https://s3.example.com/bucket", "s3.example.com?x=1"] {
            assert!(clean_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_place_is_checked_and_empty_keys_keep_the_saved_ones() {
        let place = place_from(typed("s3.example.com", "my-bucket", "/servers/one/"), None).unwrap();
        assert_eq!(place.repository(), "s3:https://s3.example.com/my-bucket/servers/one");
        for (bucket, folder) in [("", "x"), ("a/b", "x"), ("ab", "x"), ("bucket", ""), ("bucket", "a/../b"), ("bucket", "a b"), ("bucket", "a//b")] {
            assert!(place_from(typed("s3.example.com", bucket, folder), None).is_err(), "{bucket} {folder}");
        }
        let blank = |address: &str| Wanted { access_key: String::new(), secret_key: " ".into(), ..typed(address, "my-bucket", "two") };
        assert!(place_from(blank("s3.example.com"), None).is_err());
        assert_eq!(place_from(blank("s3.example.com"), Some(&place)).unwrap().secret_key, place.secret_key);
        assert!(place_from(blank("other.example.com"), Some(&place)).is_err(), "saved keys are not used for another address");
        let spaced = Wanted { secret_key: "two words".into(), ..typed("s3.example.com", "my-bucket", "x") };
        assert!(place_from(spaced, None).is_err());
    }

    #[test]
    fn a_refusal_becomes_a_plain_sentence() {
        for (said, want) in [
            ("Fatal: wrong password or no key found", "another backup password"),
            ("Fatal: unable to open config file: Stat: The specified bucket does not exist", "no bucket"),
            ("The Access Key Id you provided does not exist in our records.", "refused the keys"),
            ("The request signature we calculated does not match", "refused the keys"),
            ("Stat: Access Denied.", "refused the keys"),
            ("The authorization header is malformed; the region 'us-east-1' is wrong", "another region"),
            ("dial tcp: lookup s3.example.com: no such host", "no server at this address"),
            ("x509: certificate signed by unknown authority", "valid certificate"),
            ("dial tcp 192.0.2.1:443: i/o timeout", "did not answer"),
            ("something new", "could not be used"),
        ] {
            assert!(plain_reason(said).contains(want), "{said} -> {}", plain_reason(said));
        }
        assert!(nothing_there("Fatal: unable to open config file: Stat: The specified key does not exist.\nIs there"));
        assert!(!nothing_there("Fatal: unable to open config file: Stat: The specified bucket does not exist"));
        assert!(!nothing_there("Fatal: unable to open config file: Stat: Access Denied."));
    }

    #[test]
    fn a_copy_that_failed_is_tried_again_later_and_later() {
        let now = Utc::now();
        let mut st = CopyState { pending: true, ..Default::default() };
        assert!(st.due(now));
        let waits: Vec<i64> = (0..5)
            .map(|_| {
                st.failed("The storage did not answer.", now);
                (st.retry_at.unwrap() - now).num_minutes()
            })
            .collect();
        assert_eq!(waits, [10, 60, 360, 1440, 1440]);
        assert!(st.pending && !st.due(now) && st.due(now + Span::days(1)));
        st.copied(now, now);
        assert!(!st.pending && st.error.is_none() && st.copied_at.is_some());
    }

    #[tokio::test]
    async fn the_saved_place_is_only_readable_by_root_and_never_shown() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("backup-offsite.json");
        assert!(read_place(&file).await.is_none());
        let place = place_from(typed("s3.example.com", "my-bucket", "one"), None).unwrap();
        crate::fs_atomic::write(&file, &serde_json::to_vec(&place).unwrap(), 0o600).await.unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(read_place(&file).await.unwrap() == place);
        assert_eq!(suggested_folder("Panel.Example.com"), "panel.example.com");
        assert_eq!(suggested_folder(""), "server-backups");
    }

    #[tokio::test]
    #[ignore = "needs restic and an S3 test server at TEST_S3_ADDRESS with the bucket backup-test"]
    async fn a_backup_is_copied_to_s3_and_can_be_read_back() {
        let Ok(address) = std::env::var("TEST_S3_ADDRESS") else { return };
        let dir = tempfile::tempdir().unwrap();
        let (repo, data, back) = (dir.path().join("repo"), dir.path().join("data"), dir.path().join("back"));
        std::fs::create_dir(&data).unwrap();
        let cfg = Config {
            restic_password: "the backup password".into(),
            restic_repository: repo.to_str().unwrap().into(),
            socket_path: "/nonexistent/agent.sock".into(),
            agent_token: String::new(),
            panel_db_path: "/nonexistent/panel.db".into(),
            mariadb_url: String::new(),
            panel_host: "panel.example.com".into(),
            acme_email: String::new(),
            acme_directory: String::new(),
            vps_panel_gid: 0,
            vps_panel_uid: None,
            apps_uid: 0,
            apps_gid: 0,
        };
        let place = |bucket: &str, folder: String| Place {
            address: address.clone(),
            bucket: bucket.into(),
            folder,
            region: String::new(),
            access_key: "test".into(),
            secret_key: "test".into(),
        };
        let folder = format!("run-{}", uuid::Uuid::new_v4());
        let there = place("backup-test", folder.clone());
        assert_eq!(copy_newest(&cfg, &there, &[]).await, Ok(None));

        let keep: Vec<String> = ["--group-by", "host", "--keep-last", "3"].map(String::from).to_vec();
        for n in 0..5 {
            std::fs::write(data.join("file"), format!("version {n}")).unwrap();
            exec::run_envs("restic", ["backup".as_ref(), data.as_os_str()], backups::repo_env_from_cfg(&cfg)).await.unwrap();
            let copied = copy_newest(&cfg, &there, &keep).await.unwrap();
            assert!(copied.is_some_and(|t| Utc::now() - t < Span::minutes(1)));
        }
        let env = there.env(&cfg.restic_password);
        let list = exec::run_envs("restic", ["snapshots", "--json"], env.clone()).await.unwrap().stdout;
        assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&list).unwrap().len(), 3);
        exec::run_envs("restic", ["restore".as_ref(), "latest".as_ref(), "--target".as_ref(), back.as_os_str()], env)
            .await
            .unwrap();
        let restored = back.join(data.strip_prefix("/").unwrap()).join("file");
        assert_eq!(std::fs::read_to_string(restored).unwrap(), "version 4");

        let other = Config { restic_password: "another".into(), ..cfg.clone() };
        let taken = connect(&other, &there, CONNECT_LIMIT).await.unwrap_err();
        assert!(plain_reason(&taken).contains("another backup password"), "{taken}");
        let missing = connect(&cfg, &place("no-such-bucket", folder), CONNECT_LIMIT).await.unwrap_err();
        assert!(plain_reason(&missing).contains("no bucket"), "{missing}");
    }
}
