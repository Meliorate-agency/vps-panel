use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::TaskAccepted;
use crate::ipc::tasks::TaskHandle;
use crate::state::AppState;
use super::backup_schedule::{self, Every, Finished, Outcome, Schedule};
use super::backup_space::{self, Space};
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Snapshot {
    pub id: String,
    pub time: String,
    pub paths: Vec<String>,
    pub hostname: String,
    pub incomplete: bool,
}

const INCOMPLETE_TAG: &str = "vps-panel-no-database-dump";

fn has_incomplete_tag(snapshot: &serde_json::Value) -> bool {
    snapshot
        .get("tags")
        .and_then(|v| v.as_array())
        .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(INCOMPLETE_TAG)))
}

#[derive(Deserialize)]
pub struct RunReq {
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct RestoreReq {
    pub snapshot: String,
    #[serde(default)]
    pub target: String,
}

const RESTORE_ROOT: &str = "/srv/drive/restores";

const DEFAULT_PATHS: &[&str] = &[
    "/etc/nginx/sites-available",
    "/etc/systemd/system",
    "/etc/vps-panel",
    "/etc/postfix",
    "/etc/dovecot",
    "/etc/rspamd",
    "/etc/powerdns",
    "/var/lib/vps-panel",
    "/var/vmail",
    "/srv/apps",
    crate::handlers::files::DRIVE_DIR,
];

const DOCKER_VOLUMES: &str = "/var/lib/docker/volumes";

const WEBSITES: &str = "/var/www";

const DKIM_KEYS: &str = "/var/lib/rspamd/dkim";

const OPTIONAL_PATHS: &[&str] = &[DUMP_ROOT, DOCKER_VOLUMES, WEBSITES, DKIM_KEYS];

fn default_backup_paths() -> Vec<String> {
    default_backup_paths_where(|p| std::path::Path::new(p).is_dir())
}

fn default_backup_paths_where(is_dir: impl Fn(&str) -> bool) -> Vec<String> {
    let mut paths: Vec<String> = DEFAULT_PATHS.iter().map(|s| s.to_string()).collect();
    for &optional in OPTIONAL_PATHS {
        if is_dir(optional) {
            paths.push(optional.to_string());
        }
    }
    paths
}

fn validate_backup_path(p: &str) -> AgentResult<()> {
    if !p.starts_with('/')
        || p.split('/').any(|seg| seg == "..")
        || p.chars().any(|c| c.is_control())
    {
        return Err(AgentError::Invalid(format!("invalid backup path: {p}")));
    }
    let allowed = DEFAULT_PATHS
        .iter()
        .chain(OPTIONAL_PATHS)
        .any(|root| p == *root || p.starts_with(&format!("{root}/")));
    if !allowed {
        return Err(AgentError::Invalid(format!(
            "backup path '{p}' is not under an allowed backup root"
        )));
    }
    Ok(())
}

fn validate_restore(snapshot: &str, target: &str) -> AgentResult<String> {
    let snap_ok = snapshot == "latest"
        || (!snapshot.is_empty() && snapshot.chars().all(|c| c.is_ascii_hexdigit()));
    if !snap_ok {
        return Err(AgentError::Invalid(
            "invalid snapshot id (expected a restic id or 'latest')".into(),
        ));
    }
    if target.trim().is_empty() {
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        return Ok(format!("{RESTORE_ROOT}/{snapshot}-{stamp}"));
    }
    let target = target.trim().trim_end_matches('/');
    let Some(name) = target.strip_prefix(&format!("{RESTORE_ROOT}/")) else {
        return Err(AgentError::Invalid(format!(
            "restores go into a new folder under {RESTORE_ROOT}/, not over live paths"
        )));
    };
    if name.is_empty()
        || name.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || name.chars().any(|c| c.is_control())
    {
        return Err(AgentError::Invalid("invalid restore folder name".into()));
    }
    if std::path::Path::new(target).exists() {
        return Err(AgentError::Conflict(format!(
            "{target} already exists - restore into a new folder"
        )));
    }
    Ok(target.to_string())
}

pub async fn list(State(state): State<AppState>) -> AgentResult<Json<Vec<Snapshot>>> {
    if !is_repo_initialized(&state).await? {
        return Ok(Json(Vec::new()));
    }
    let env = repo_env(&state);
    let out = exec::run_envs(
        "restic",
        ["snapshots", "--no-lock", "--json"],
        env,
    )
    .await?;
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&out.stdout).unwrap_or_default();
    let mut snapshots = Vec::with_capacity(parsed.len());
    for s in parsed {
        snapshots.push(Snapshot {
            id: s.get("short_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            time: s.get("time").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            paths: s
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            hostname: s.get("hostname").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            incomplete: has_incomplete_tag(&s),
        });
    }
    Ok(Json(snapshots))
}

pub async fn run(
    State(state): State<AppState>,
    Json(req): Json<RunReq>,
) -> AgentResult<Json<TaskAccepted>> {
    if let Some(paths) = &req.paths {
        for p in paths {
            validate_backup_path(p)?;
        }
    }
    if state.tasks.any_live_with_prefix("backups.") {
        return Err(AgentError::Conflict("a backup or restore is already running".into()));
    }
    if state.tasks.any_live_with_prefix("snapshots.") {
        return Err(AgentError::Conflict(
            "a server snapshot is being made, pulled or imported; wait for it to finish".into(),
        ));
    }
    let task_id = start(&state, req.paths, false, BLOCKS)?;
    Ok(Json(TaskAccepted { task_id }))
}

const BLOCKS: &[&str] = &["backups.", "snapshots.", super::server_reset::TASK_KIND];

const RUN_KIND: &str = "backups.run";
pub const AUTO_KIND: &str = "backups.run:auto";

pub static REPOSITORY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn start(
    state: &AppState,
    paths: Option<Vec<String>>,
    automatic: bool,
    never_beside: &[&str],
) -> AgentResult<String> {
    let task = state.tasks.create_alone(if automatic { AUTO_KIND } else { RUN_KIND }, never_beside)?;
    let task_id = task.id.clone();
    backup_schedule::began(&state.panel_db, &task_id, automatic);
    let state = state.clone();
    tokio::spawn(async move {
        task.start();
        let done = {
            let _alone = REPOSITORY.lock().await;
            back_up(&state, paths, &task).await
        };
        if let Some(message) = &done.message {
            task.log(message.clone());
        }
        backup_schedule::ended(&state.panel_db, &done);
        if done.complete {
            super::backup_offsite::wanted(&state.panel_db);
        }
        task.finish(done.outcome == Some(Outcome::Ok));
    });
    Ok(task_id)
}

fn failed(message: impl Into<String>) -> Finished {
    Finished { outcome: Some(Outcome::Failed), message: Some(message.into()), ..Default::default() }
}

struct Problem {
    log: String,
    plain: &'static str,
}

struct Written {
    problems: Vec<Problem>,
    dumps_ok: bool,
    code: i32,
    summary: Option<Summary>,
}

async fn back_up(state: &AppState, paths: Option<Vec<String>>, task: &TaskHandle) -> Finished {
    let cfg = &state.config;
    let env = repo_env_from_cfg(cfg);
    let keep = retention(&backup_schedule::schedule(&state.panel_db));
    if let Err(e) = ensure_repo(cfg).await {
        task.log(format!("cannot open the backup repository: {e}"));
        return failed("The backup folder could not be opened, so nothing was backed up.");
    }
    if adopt_old_dump_root(std::path::Path::new(OLD_DUMP_ROOT), std::path::Path::new(DUMP_ROOT)).await {
        task.log(format!("moved {OLD_DUMP_ROOT} to {DUMP_ROOT}: database dumps are written there now"));
    }
    let local = local_repository(&cfg.restic_repository);
    let space = Space::new(std::iter::once(DUMP_ROOT.into()).chain(local.clone()).collect());
    if space.shortage().is_some() && local.is_some() {
        match make_room(&env, &keep).await {
            Ok(true) => task.log("little free disk space: backups that are no longer kept were removed first"),
            Ok(false) => {}
            Err(e) => task.log(format!("older backups could not be removed: {e}")),
        }
    }
    if let Some(short) = space.shortage() {
        return failed(short);
    }
    let everything = paths.is_none();
    let paths = paths.unwrap_or_else(default_backup_paths);
    let written = match space.guard(write_backup(&state.panel_db, &env, &paths, task)).await {
        Ok(written) => written,
        Err(free) => {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            remove_cut_off_dumps().await;
            if local.is_some() {
                if let Err(e) = give_space_back(&env).await {
                    task.log(format!("what this backup had written could not be removed: {e}"));
                }
            }
            return failed(backup_space::stopped(free));
        }
    };
    let Written { mut problems, dumps_ok, code, summary } = written;
    if code == 3 {
        problems.push(Problem {
            log: "restic could not read some files, so this snapshot is incomplete (see its error lines above)".into(),
            plain: "Some files could not be read, so they are not in this backup.",
        });
    } else if code != 0 {
        task.log(format!("restic backup failed (exit {code})"));
        return failed("The backup could not be written, so nothing was backed up.");
    }
    if dumps_ok && paths.iter().any(|p| p == DUMP_ROOT) && remove_old_dump_root().await {
        task.log(format!("removed {OLD_DUMP_ROOT}: database dumps are written to {DUMP_ROOT} now"));
    }
    match prune_args(dumps_ok, &keep) {
        None => task.log("old backups are all kept: this one has no complete database dump"),
        Some(forget) => {
            if paths.iter().any(|p| p == DUMP_ROOT) {
                if let Err(e) = forget_incomplete(&env, task).await {
                    problems.push(Problem {
                        log: format!("older backups without a database dump could not be removed: {e}"),
                        plain: "Older incomplete backups could not be removed.",
                    });
                }
            }
            task.log(format!("restic {}", forget.join(" ")));
            let pruned = exec::run_streaming_envs("restic", forget, env.clone(), |line| task.log(line.to_string()))
                .await
                .unwrap_or(-1);
            if pruned != 0 {
                problems.push(Problem {
                    log: format!("restic forget/prune failed (exit {pruned}); old snapshots were kept"),
                    plain: "Old backups could not be removed.",
                });
            }
        }
    }
    if !problems.is_empty() {
        let all: Vec<&str> = problems.iter().map(|p| p.log.as_str()).collect();
        task.log(format!("backup finished with problems: {}", all.join("; ")));
    }
    let plain: Vec<&str> = problems.iter().map(|p| p.plain).collect();
    Finished {
        outcome: Some(if problems.is_empty() { Outcome::Ok } else { Outcome::Partial }),
        message: (!plain.is_empty()).then(|| plain.join(" ")),
        complete: dumps_ok && everything,
        total_bytes: summary.as_ref().map(|s| s.total_bytes_processed),
        added_bytes: summary.as_ref().map(|s| s.data_added),
        repository_bytes: match local {
            Some(dir) => folder_size(&dir).await,
            None => None,
        },
    }
}

async fn write_backup(
    panel_db: &crate::db::PanelDb,
    env: &Env,
    paths: &[String],
    task: &TaskHandle,
) -> Written {
    let mut problems: Vec<Problem> = Vec::new();
    if let Err(e) = dump_mariadb(task).await {
        problems.push(Problem {
            log: format!("MariaDB dump failed: {e}"),
            plain: "The MariaDB databases could not be copied into this backup.",
        });
    }
    let mut warnings: Vec<Problem> = Vec::new();
    match dump_postgres(task).await {
        Ok(None) => {}
        Ok(Some(warning)) => warnings.push(Problem {
            log: warning,
            plain: "PostgreSQL is not running, so this backup holds its last earlier copy.",
        }),
        Err(e) => problems.push(Problem {
            log: format!("PostgreSQL dump failed: {e}"),
            plain: "The PostgreSQL databases could not be copied into this backup.",
        }),
    }
    if let Err(e) = dump_panel_db(panel_db, task).await {
        problems.push(Problem {
            log: format!("panel.db copy failed: {e}"),
            plain: "The panel's own database could not be copied into this backup.",
        });
    }
    for p in problems.iter().chain(&warnings) {
        task.log(p.log.clone());
    }
    let dumps_ok = problems.is_empty();
    problems.extend(warnings);
    let mut status = StatusThrottle::default();
    let mut summary = None;
    let code = exec::run_streaming_envs("restic", backup_args(paths, dumps_ok), env.clone(), |line| {
        if let Some(found) = parse_summary(line) {
            summary = Some(found);
        }
        if status.keep(line, std::time::Instant::now()) {
            task.log(line.to_string());
        }
    })
    .await
    .unwrap_or(-1);
    Written { problems, dumps_ok, code, summary }
}

fn backup_args(paths: &[String], dumps_ok: bool) -> Vec<String> {
    let mut args: Vec<String> = vec!["backup".into(), "--json".into()];
    if !dumps_ok {
        args.extend(["--tag".into(), INCOMPLETE_TAG.into()]);
    }
    args.extend(BACKUP_EXCLUDES.iter().map(|exclude| format!("--exclude={exclude}")));
    args.extend(paths.iter().cloned());
    args
}

#[derive(Deserialize)]
struct Summary {
    message_type: String,
    total_bytes_processed: u64,
    data_added: u64,
}

fn parse_summary(line: &str) -> Option<Summary> {
    serde_json::from_str::<Summary>(line).ok().filter(|s| s.message_type == "summary")
}

pub fn local_repository(repository: &str) -> Option<std::path::PathBuf> {
    (!REMOTE_BACKENDS.iter().any(|b| repository.starts_with(b)))
        .then(|| repository.strip_prefix("local:").unwrap_or(repository).into())
}

async fn folder_size(dir: &std::path::Path) -> Option<u64> {
    let out = exec::run("du", ["-sb".as_ref(), dir.as_os_str()]).await.ok()?;
    out.stdout.split_whitespace().next()?.parse().ok()
}

async fn make_room(env: &Env, keep: &[String]) -> AgentResult<bool> {
    let list = exec::run_envs("restic", ["snapshots", "--json"], env.clone()).await?.stdout;
    if newest_complete(&list).is_none() || !incomplete_ids(&list).is_empty() {
        return Ok(false);
    }
    let mut args = prune_args(true, keep).unwrap_or_default();
    args.extend(NO_REPACK.map(String::from));
    exec::run_envs("restic", args, env.clone()).await?;
    Ok(true)
}

const NO_REPACK: [&str; 2] = ["--max-repack-size", "0"];

async fn give_space_back(env: &Env) -> AgentResult<()> {
    let _ = exec::run_envs("restic", ["unlock"], env.clone()).await;
    exec::run_envs("restic", ["prune", NO_REPACK[0], NO_REPACK[1]], env.clone()).await.map(|_| ())
}

async fn remove_cut_off_dumps() {
    let root = std::path::Path::new(DUMP_ROOT);
    remove_old_dump(&root.join("mariadb/all-databases.sql")).await;
    if exec::run("systemctl", ["is-active", "--quiet", "postgresql"]).await.is_ok() {
        remove_old_dump(&root.join("postgres/all-databases.sql")).await;
    }
}

pub fn newest_complete(snapshots: &str) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
    let parsed: Vec<serde_json::Value> = serde_json::from_str(snapshots).unwrap_or_default();
    parsed
        .iter()
        .filter(|s| !has_incomplete_tag(s))
        .filter_map(|s| {
            let time = chrono::DateTime::parse_from_rfc3339(s.get("time")?.as_str()?).ok()?;
            Some((s.get("id")?.as_str()?.to_string(), time.to_utc()))
        })
        .filter(|(id, _)| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()))
        .max_by_key(|(_, time)| *time)
}

async fn forget_incomplete(env: &Env, task: &TaskHandle) -> AgentResult<()> {
    let out = exec::run_envs("restic", ["snapshots", "--json", "--tag", INCOMPLETE_TAG], env.clone()).await?;
    let ids = incomplete_ids(&out.stdout);
    if ids.is_empty() {
        return Ok(());
    }
    let args: Vec<&str> = std::iter::once("forget").chain(ids.iter().map(String::as_str)).collect();
    exec::run_envs("restic", args, env.clone()).await?;
    task.log(format!("removed {} older backup(s) without a complete database dump: this one is complete", ids.len()));
    Ok(())
}

fn incomplete_ids(snapshots: &str) -> Vec<String> {
    let parsed: Vec<serde_json::Value> = serde_json::from_str(snapshots).unwrap_or_default();
    parsed
        .iter()
        .filter(|s| has_incomplete_tag(s))
        .filter_map(|s| s.get("id").and_then(|v| v.as_str()))
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()))
        .map(String::from)
        .collect()
}

const STATUS_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Default)]
struct StatusThrottle {
    last: Option<std::time::Instant>,
}

impl StatusThrottle {
    fn keep(&mut self, line: &str, now: std::time::Instant) -> bool {
        if !line.starts_with(r#"{"message_type":"status""#) {
            return true;
        }
        if self.last.is_some_and(|t| now.duration_since(t) < STATUS_EVERY) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

const RETENTION: &[&str] = &[
    "--group-by", "host", "--keep-daily", "7", "--keep-weekly", "4", "--keep-monthly", "6",
];

pub fn retention(s: &Schedule) -> Vec<String> {
    let mut keep: Vec<String> = RETENTION.iter().map(|a| a.to_string()).collect();
    let latest = match (s.enabled, s.keep, s.every) {
        (false, ..) => return keep,
        (_, 0, Every::SixHours) => 4,
        (_, 0, Every::TwelveHours) => 2,
        (_, 0, _) => return keep,
        (_, chosen, _) => {
            keep.truncate(2);
            chosen
        }
    };
    keep.extend(["--keep-last".into(), latest.to_string()]);
    keep
}

pub fn prune_args(dumps_ok: bool, keep: &[String]) -> Option<Vec<String>> {
    dumps_ok.then(|| std::iter::once("forget".into()).chain(keep.iter().cloned()).chain(["--prune".into()]).collect())
}

const BACKUP_EXCLUDES: &[&str] = &[
    "node_modules",
    "**/.next/cache",
    "/var/lib/vps-panel/build-snapshots",
    crate::nginx_template::ACME_WEBROOT,
];

const DUMP_ROOT: &str = "/var/backups/vps-panel-db-dumps";

const OLD_DUMP_ROOT: &str = "/var/lib/vps-panel/db-dumps";

async fn adopt_old_dump_root(old: &std::path::Path, new: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let ours = |m: &std::fs::Metadata| m.is_dir() && m.uid() == nix::unistd::getuid().as_raw();
    if tokio::fs::symlink_metadata(new).await.is_ok() {
        return false;
    }
    if !tokio::fs::symlink_metadata(old).await.is_ok_and(|m| ours(&m)) {
        return false;
    }
    if tokio::fs::rename(old, new).await.is_err() {
        return false;
    }
    if tokio::fs::symlink_metadata(new).await.is_ok_and(|m| ours(&m)) {
        return true;
    }
    if tokio::fs::remove_dir_all(new).await.is_err() {
        let _ = tokio::fs::remove_file(new).await;
    }
    false
}

async fn remove_old_dump_root() -> bool {
    if tokio::fs::symlink_metadata(OLD_DUMP_ROOT).await.is_err() {
        return false;
    }
    match tokio::fs::remove_dir_all(OLD_DUMP_ROOT).await {
        Ok(()) => true,
        Err(_) => tokio::fs::remove_file(OLD_DUMP_ROOT).await.is_ok(),
    }
}

fn restored_dump_dirs(target: &str) -> [String; 2] {
    [format!("{target}{DUMP_ROOT}"), format!("{target}{OLD_DUMP_ROOT}")]
}

async fn private_dump_dir(name: &str) -> AgentResult<std::path::PathBuf> {
    let root = std::path::Path::new(DUMP_ROOT);
    crate::fs_atomic::ensure_dir(root, 0o700).await?;
    crate::fs_atomic::chmod(root, 0o700).await?;
    crate::fs_atomic::chown_blocking(root, 0, 0)?;
    let dir = root.join(name);
    crate::fs_atomic::ensure_dir(&dir, 0o700).await?;
    crate::fs_atomic::chmod(&dir, 0o700).await?;
    crate::fs_atomic::chown_blocking(&dir, 0, 0)?;
    Ok(dir)
}

async fn remove_old_dump(path: &std::path::Path) {
    let _ = tokio::fs::remove_file(path).await;
}

fn postgres_installed(etc: &std::path::Path) -> bool {
    let folders = |dir: &std::path::Path| {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>()
    };
    folders(etc).iter().flat_map(|version| folders(version)).any(|cluster| cluster.join("postgresql.conf").exists())
}

fn stopped_postgres(last_dump: Option<chrono::DateTime<chrono::Utc>>) -> AgentResult<Option<String>> {
    let Some(at) = last_dump else {
        return Err(AgentError::Conflict(
            "PostgreSQL is installed but not running, and there is no earlier dump of it. Start it, or uninstall it if it is not needed".into(),
        ));
    };
    Ok(Some(format!(
        "PostgreSQL is installed but not running: this backup holds its dump of {}. Start it, or uninstall it if it is not needed",
        at.format("%Y-%m-%d %H:%M UTC")
    )))
}

async fn dump_postgres(task: &TaskHandle) -> AgentResult<Option<String>> {
    if exec::run("systemctl", ["is-active", "--quiet", "postgresql"]).await.is_err() {
        let last = std::path::Path::new(DUMP_ROOT).join("postgres/all-databases.sql");
        if postgres_installed(std::path::Path::new("/etc/postgresql")) {
            let at = tokio::fs::metadata(&last).await.ok().and_then(|m| m.modified().ok()).map(Into::into);
            return stopped_postgres(at);
        }
        remove_old_dump(&last).await;
        return Ok(None);
    }
    let dir = private_dump_dir("postgres").await?;
    let path = dir.join("all-databases.sql");
    remove_old_dump(&path).await;
    task.log(format!("pg_dumpall -> {}", path.display()));
    let target = path.to_string_lossy().into_owned();
    let mut said = String::new();
    let ended = exec::run_streaming_limited(
        "sh",
        [
            "-c",
            r#"umask 077 && runuser -u postgres -- pg_dumpall > "$1""#,
            "pg-dump",
            target.as_str(),
        ],
        Vec::<(&str, &str)>::new(),
        PG_DUMP_LIMIT,
        |line| said = line.to_string(),
    )
    .await?;
    match ended {
        exec::Ended::Exited(0) => Ok(None),
        exec::Ended::Exited(code) => Err(AgentError::Other(anyhow::anyhow!("pg_dumpall ended with {code}: {said}"))),
        exec::Ended::TimedOut => Err(AgentError::Other(anyhow::anyhow!("pg_dumpall did not finish in time"))),
    }
}

const PG_DUMP_LIMIT: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

async fn dump_panel_db(
    panel_db: &crate::db::PanelDb,
    task: &TaskHandle,
) -> AgentResult<()> {
    let dir = private_dump_dir("panel").await?;
    let path = dir.join("panel.db");
    let _ = tokio::fs::remove_file(&path).await;
    task.log(format!("panel.db -> {}", path.display()));
    let target = path.to_string_lossy().into_owned();
    panel_db.with(|conn| conn.execute("VACUUM INTO ?1", rusqlite::params![target]).map(|_| ()))
}

pub async fn restore(
    State(state): State<AppState>,
    Json(req): Json<RestoreReq>,
) -> AgentResult<Json<TaskAccepted>> {
    let target = validate_restore(&req.snapshot, &req.target)?;
    if state.tasks.any_live_with_prefix("backups.") {
        return Err(AgentError::Conflict("a backup or restore is already running".into()));
    }
    if state.tasks.any_live_with_prefix("snapshots.") {
        return Err(AgentError::Conflict(
            "a server snapshot is being made, pulled or imported; wait for it to finish".into(),
        ));
    }
    crate::fs_atomic::ensure_dir(std::path::Path::new(RESTORE_ROOT), 0o700).await?;
    let task = state.tasks.create_alone(&format!("backups.restore:{}", req.snapshot), &["backups.", "snapshots.", super::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    let cfg = state.config.clone();
    tokio::spawn(async move {
        task.start();
        remove_stale_locks(&cfg).await;
        let env = repo_env_owned(&cfg);
        let env_refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        task.log(format!("restoring snapshot {} into {target}", req.snapshot));
        let code = exec::run_streaming_envs(
            "restic",
            ["restore", &req.snapshot, "--target", &target],
            env_refs,
            |line| task.log(line.to_string()),
        )
        .await
        .unwrap_or(-1);
        for dir in restored_dump_dirs(&target) {
            if std::path::Path::new(&dir).is_dir() {
                task.log(format!("database dumps of this snapshot: {dir}"));
            }
        }
        task.finish(code == 0);
    });
    Ok(Json(TaskAccepted { task_id }))
}

async fn is_repo_initialized(state: &AppState) -> AgentResult<bool> {
    let env = repo_env(state);
    repo_exists(
        exec::run_envs("restic", ["snapshots", "--no-lock", "--latest", "1", "--json"], env).await,
        &state.config.restic_repository,
    )
}

fn repo_exists(read: AgentResult<exec::ExecOutput>, repository: &str) -> AgentResult<bool> {
    match read {
        Ok(_) => Ok(true),
        Err(e) if repo_is_missing(&e, repository) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn remove_stale_locks(cfg: &crate::config::Config) {
    let _ = exec::run_envs("restic", ["unlock"], repo_env_from_cfg(cfg)).await;
}

pub async fn ensure_repo(cfg: &crate::config::Config) -> AgentResult<()> {
    remove_stale_locks(cfg).await;
    ensure_repo_at(&cfg.restic_repository, repo_env_from_cfg(cfg)).await
}

async fn ensure_repo_at(repository: &str, env: Vec<(&'static str, String)>) -> AgentResult<()> {
    let failed = match exec::run_envs("restic", ["snapshots", "--latest", "1"], env.clone()).await {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };
    if !repo_is_missing(&failed, repository) {
        return Err(failed);
    }
    let _ = tokio::fs::create_dir_all(repository).await;
    match exec::run_envs("restic", ["init"], env).await {
        Ok(_) => Ok(()),
        Err(init) => Err(AgentError::Other(anyhow::anyhow!(
            "{init} (restic init, tried because of: {failed})"
        ))),
    }
}

const REMOTE_BACKENDS: &[&str] = &["sftp:", "s3:", "b2:", "azure:", "gs:", "swift:", "rest:", "rclone:"];

fn repo_is_missing(failed: &AgentError, repository: &str) -> bool {
    let AgentError::Subprocess { code, stderr, .. } = failed else {
        return false;
    };
    if *code != 10 && !stderr.contains("unable to open config file") {
        return false;
    }
    if REMOTE_BACKENDS.iter().any(|b| repository.starts_with(b)) {
        return true;
    }
    let dir = std::path::Path::new(repository.strip_prefix("local:").unwrap_or(repository));
    let no_config = matches!(
        std::fs::symlink_metadata(dir.join("config")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    let no_keys = std::fs::read_dir(dir.join("keys")).map_or(true, |mut d| d.next().is_none());
    no_config && no_keys
}

async fn dump_mariadb(task: &TaskHandle) -> AgentResult<()> {
    let dump_dir = private_dump_dir("mariadb").await?;
    let _ = tokio::fs::remove_dir_all("/var/lib/vps-panel/mariadb-dump").await;
    let dump_path = dump_dir.join("all-databases.sql");
    remove_old_dump(&dump_path).await;
    task.log(format!("mariadb-dump -> {}", dump_path.display()));
    exec::run("mariadb-dump", mariadb_dump_args(dump_path.to_str().unwrap())).await.map(|_| ())
}

fn mariadb_dump_args(target: &str) -> [&str; 8] {
    [
        "--all-databases",
        "--single-transaction",
        "--quick",
        "--lock-tables=0",
        "--routines",
        "--events",
        "--result-file",
        target,
    ]
}

fn repo_env(state: &AppState) -> Vec<(&'static str, String)> {
    repo_env_from_cfg(&state.config)
}

fn repo_env_owned(cfg: &crate::config::Config) -> Vec<(String, String)> {
    repo_env_from_cfg(cfg)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

pub type Env = Vec<(&'static str, String)>;

pub fn repo_env_from_cfg(cfg: &crate::config::Config) -> Env {
    vec![
        ("RESTIC_PASSWORD", cfg.restic_password.clone()),
        ("RESTIC_REPOSITORY", cfg.restic_repository.clone()),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        backup_args, exec, folder_size, give_space_back, incomplete_ids, local_repository, make_room, mariadb_dump_args,
        newest_complete, parse_summary, postgres_installed, prune_args, repo_exists, retention, stopped_postgres, Every,
        Schedule,
        adopt_old_dump_root, default_backup_paths_where, ensure_repo_at, repo_is_missing, restored_dump_dirs,
        validate_backup_path, validate_restore, StatusThrottle, BACKUP_EXCLUDES, DKIM_KEYS, DUMP_ROOT,
        OLD_DUMP_ROOT, RESTORE_ROOT, RETENTION, STATUS_EVERY, WEBSITES,
    };
    use crate::error::AgentError;

    #[test]
    fn static_websites_and_dkim_keys_are_backed_up_when_the_box_has_them() {
        assert_eq!(WEBSITES, "/var/www");
        assert_eq!(DKIM_KEYS, "/var/lib/rspamd/dkim");
        let without_mail = default_backup_paths_where(|p| p != DKIM_KEYS);
        assert!(without_mail.iter().any(|p| p == WEBSITES));
        assert!(!without_mail.iter().any(|p| p == DKIM_KEYS));
        let with_mail = default_backup_paths_where(|_| true);
        assert!(with_mail.iter().any(|p| p == WEBSITES));
        assert!(with_mail.iter().any(|p| p == DKIM_KEYS));
        let bare = default_backup_paths_where(|_| false);
        assert!(bare.iter().any(|p| p == "/var/vmail"));
        assert!(!bare.iter().any(|p| p == WEBSITES || p == DUMP_ROOT));

        for ok in [
            "/var/www",
            "/var/www/example.com",
            "/var/lib/rspamd/dkim",
            "/var/lib/rspamd/dkim/example.com.default.key",
        ] {
            assert!(validate_backup_path(ok).is_ok(), "{ok} should be allowed");
        }
        for bad in ["/var/lib/rspamd", "/var/lib/rspamd/bayes.sqlite", "/var/wwwx", "/var/lib/rspamd/dkim-old"] {
            assert!(validate_backup_path(bad).is_err(), "{bad} should be refused");
        }

        assert!(BACKUP_EXCLUDES.contains(&"/var/www/vps-panel-acme"));
        assert!(BACKUP_EXCLUDES.contains(&crate::nginx_template::ACME_WEBROOT));
    }

    #[test]
    fn restores_only_into_a_new_folder_under_the_restore_root() {
        assert!(validate_restore("latest", "/").is_err());
        assert!(validate_restore("latest", "/etc").is_err());
        assert!(validate_restore("latest", RESTORE_ROOT).is_err());
        assert!(validate_restore("latest", "/srv/drive/restores/../etc").is_err());
        assert!(validate_restore("latest", "/srv/drive/restores//x").is_err());
        assert_eq!(
            validate_restore("abc123", "/srv/drive/restores/before-upgrade/").unwrap(),
            "/srv/drive/restores/before-upgrade"
        );
        assert!(validate_restore("abc123", "")
            .unwrap()
            .starts_with("/srv/drive/restores/abc123-"));
        assert!(validate_restore("not-hex!", "").is_err());
    }

    #[test]
    fn restic_progress_lines_are_thinned_out_and_nothing_else() {
        let status = r#"{"message_type":"status","percent_done":0.5,"total_files":10,"files_done":5}"#;
        let error = r#"{"message_type":"error","error":{},"during":"archival","item":"/srv/apps/x"}"#;
        let summary = r#"{"message_type":"summary","files_new":3,"snapshot_id":"abc123"}"#;
        let start = std::time::Instant::now();
        let mut t = StatusThrottle::default();
        assert!(t.keep(status, start));
        assert!(!t.keep(status, start + STATUS_EVERY / 2));
        assert!(t.keep(error, start + STATUS_EVERY / 2));
        assert!(t.keep(summary, start + STATUS_EVERY / 2));
        assert!(t.keep("plain text from restic", start + STATUS_EVERY / 2));
        assert!(t.keep(status, start + STATUS_EVERY));
        assert!(!t.keep(status, start + STATUS_EVERY + STATUS_EVERY / 2));
    }

    #[test]
    fn old_backups_are_only_pruned_after_complete_database_dumps() {
        let keep = retention(&Schedule::default());
        assert_eq!(prune_args(false, &keep), None);
        let args = prune_args(true, &keep).unwrap();
        assert_eq!((args[0].as_str(), args[args.len() - 1].as_str()), ("forget", "--prune"));
        assert!(args.iter().any(|a| a == "--keep-daily"));
    }

    #[test]
    fn what_is_kept_only_changes_when_automatic_backups_are_on() {
        let keep = |enabled, every, keep| retention(&Schedule { enabled, every, keep, ..Default::default() }).join(" ");
        let usual = "--group-by host --keep-daily 7 --keep-weekly 4 --keep-monthly 6";
        assert_eq!(keep(false, Every::SixHours, 5), usual);
        assert_eq!(keep(true, Every::Day, 0), usual);
        assert_eq!(keep(true, Every::Week, 0), usual);
        assert_eq!(keep(true, Every::SixHours, 0), format!("{usual} --keep-last 4"));
        assert_eq!(keep(true, Every::TwelveHours, 0), format!("{usual} --keep-last 2"));
        assert_eq!(keep(true, Every::Day, 14), "--group-by host --keep-last 14");
    }

    #[test]
    fn the_size_comes_from_the_last_line_restic_writes() {
        let line = r#"{"message_type":"summary","files_new":3,"data_added":120,"total_bytes_processed":4567,"snapshot_id":"abc123"}"#;
        let s = parse_summary(line).unwrap();
        assert_eq!((s.total_bytes_processed, s.data_added), (4567, 120));
        assert!(parse_summary(r#"{"message_type":"status","percent_done":0.5}"#).is_none());
        assert!(parse_summary("plain text").is_none());
        let args = backup_args(&["/etc/vps-panel".into()], false);
        assert!(args.windows(2).any(|w| w == ["--tag", "vps-panel-no-database-dump"]));
        assert!(!backup_args(&["/etc/vps-panel".into()], true).iter().any(|a| a == "--tag"));
    }

    #[test]
    fn only_a_folder_on_this_server_is_watched_for_free_space() {
        assert_eq!(local_repository("/var/backups/vps-panel"), Some("/var/backups/vps-panel".into()));
        assert_eq!(local_repository("local:/srv/x"), Some("/srv/x".into()));
        assert_eq!(local_repository("s3:https://s3.example.com/b/f"), None);
    }

    #[test]
    fn a_repository_that_cannot_be_read_is_an_error_and_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let repo = repo.to_str().unwrap();
        let read = |r| repo_exists(r, repo);
        assert!(read(Ok(exec::ExecOutput::default())).unwrap());
        assert!(!read(Err(restic_failed(10, "Fatal: repository does not exist\n"))).unwrap());
        assert!(read(Err(restic_failed(12, "Fatal: wrong password or no key found\n"))).is_err());
        assert!(read(Err(AgentError::Io(std::io::Error::from(std::io::ErrorKind::NotFound)))).is_err());
    }

    #[test]
    fn a_backup_without_a_database_dump_does_not_count_as_the_newest_owner_2026_12_23() {
        let list = r#"[
            {"id":"aa11","time":"2026-01-02T03:04:05.123456789+02:00"},
            {"id":"bb22","time":"2026-01-05T00:00:00Z"},
            {"id":"cc33","time":"2026-01-09T00:00:00Z","tags":["vps-panel-no-database-dump"]},
            {"id":"not hex","time":"2026-01-10T00:00:00Z"},
            {"id":"dd44","time":"not a time"}
        ]"#;
        let (id, time) = newest_complete(list).unwrap();
        assert_eq!((id.as_str(), time.to_rfc3339().as_str()), ("bb22", "2026-01-05T00:00:00+00:00"));
        assert_eq!(newest_complete("[]"), None);
        assert_eq!(newest_complete(r#"[{"id":"cc33","time":"2026-01-09T00:00:00Z","tags":["vps-panel-no-database-dump"]}]"#), None);
    }

    #[test]
    fn only_backups_marked_as_having_no_database_dump_are_removed_by_a_complete_one() {
        let list = r#"[
            {"id":"aa11","tags":["vps-panel-no-database-dump"]},
            {"id":"bb22"},
            {"id":"cc33","tags":["by-hand"]},
            {"id":"not hex","tags":["vps-panel-no-database-dump"]}
        ]"#;
        assert_eq!(incomplete_ids(list), ["aa11"]);
        assert!(incomplete_ids("not json").is_empty());
    }

    #[test]
    fn a_stopped_postgres_keeps_its_last_dump_and_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!postgres_installed(&dir.path().join("none")));
        std::fs::create_dir_all(dir.path().join("16/main")).unwrap();
        assert!(!postgres_installed(dir.path()));
        std::fs::write(dir.path().join("16/main/postgresql.conf"), "").unwrap();
        assert!(postgres_installed(dir.path()));
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z").unwrap().to_utc();
        assert!(stopped_postgres(Some(at)).unwrap().unwrap().contains("2026-01-02 03:04 UTC"));
        assert!(stopped_postgres(None).is_err());
    }

    #[test]
    fn events_and_routines_are_part_of_the_database_dump() {
        let args = mariadb_dump_args("/x/all-databases.sql");
        assert!(args.contains(&"--events") && args.contains(&"--routines"));
        assert_eq!(args[args.len() - 2..], ["--result-file", "/x/all-databases.sql"]);
    }

    #[test]
    fn docker_volumes_are_a_backup_root_but_not_the_rest_of_docker() {
        assert!(validate_backup_path("/var/lib/docker/volumes").is_ok());
        assert!(validate_backup_path("/var/lib/docker/volumes/n8n_data/_data").is_ok());
        assert!(validate_backup_path("/srv/apps/shop").is_ok());
        for bad in ["/var/lib/docker", "/var/lib/docker/image", "/var/lib/docker/volumes/../containers", "/etc/shadow"] {
            assert!(validate_backup_path(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn dumps_have_a_backup_root_of_their_own_outside_the_repository() {
        assert_eq!(DUMP_ROOT, "/var/backups/vps-panel-db-dumps");
        assert!(validate_backup_path(DUMP_ROOT).is_ok());
        assert!(validate_backup_path("/var/backups/vps-panel-db-dumps/mariadb").is_ok());
        for bad in ["/var/backups", "/var/backups/vps-panel", "/var/backups/vps-panel-db-dumps-old"] {
            assert!(validate_backup_path(bad).is_err(), "{bad} should be refused");
        }
        assert!(validate_backup_path(OLD_DUMP_ROOT).is_ok());
        assert_eq!(
            restored_dump_dirs("/srv/drive/restores/abc123-20260101-000000"),
            [
                "/srv/drive/restores/abc123-20260101-000000/var/backups/vps-panel-db-dumps",
                "/srv/drive/restores/abc123-20260101-000000/var/lib/vps-panel/db-dumps",
            ]
        );
        assert_eq!(RETENTION[..2], ["--group-by", "host"]);
    }

    #[tokio::test]
    async fn the_old_dump_folder_moves_to_the_new_place_once() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("db-dumps"), dir.path().join("vps-panel-db-dumps"));
        assert!(!adopt_old_dump_root(&old, &new).await);
        std::fs::create_dir_all(old.join("mariadb")).unwrap();
        std::fs::write(old.join("mariadb/all-databases.sql"), "-- dump").unwrap();
        assert!(adopt_old_dump_root(&old, &new).await);
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(new.join("mariadb/all-databases.sql")).unwrap(), "-- dump");

        std::fs::create_dir(&old).unwrap();
        assert!(!adopt_old_dump_root(&old, &new).await);
        assert!(old.is_dir());
        std::fs::remove_dir_all(&new).unwrap();
        std::fs::remove_dir(&old).unwrap();
        std::os::unix::fs::symlink(dir.path(), &old).unwrap();
        assert!(!adopt_old_dump_root(&old, &new).await);
        assert!(!new.exists());
        assert!(old.is_symlink());
    }

    fn restic_failed(code: i32, stderr: &str) -> AgentError {
        AgentError::Subprocess { cmd: "restic".into(), code, stderr: stderr.into() }
    }

    #[test]
    fn a_repository_is_only_created_where_there_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let repo_str = repo.to_str().unwrap();
        let no_repo = restic_failed(
            1,
            &format!("Fatal: unable to open config file: stat {repo_str}/config: no such file or directory\nIs there a repository at the following location?\n{repo_str}\n"),
        );
        let wrong_password = restic_failed(1, "Fatal: wrong password or no key found\n");
        let locked = restic_failed(
            1,
            "unable to create lock in backend: repository is already locked by PID 4242 on host by root (UID 0, GID 0)\n",
        );

        assert!(repo_is_missing(&no_repo, repo_str));
        std::fs::create_dir(&repo).unwrap();
        assert!(repo_is_missing(&no_repo, repo_str));
        assert!(repo_is_missing(&no_repo, &format!("local:{repo_str}")));
        assert!(repo_is_missing(&restic_failed(10, "Fatal: repository does not exist\n"), repo_str));

        assert!(!repo_is_missing(&wrong_password, repo_str));
        assert!(!repo_is_missing(&restic_failed(12, "Fatal: wrong password or no key found\n"), repo_str));
        assert!(!repo_is_missing(&locked, repo_str));
        assert!(!repo_is_missing(&restic_failed(11, "repository is already locked\n"), repo_str));
        let not_installed = AgentError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!repo_is_missing(&not_installed, repo_str));

        std::fs::create_dir(repo.join("keys")).unwrap();
        assert!(repo_is_missing(&no_repo, repo_str));
        std::fs::write(repo.join("keys").join("0a1b2c"), "{}").unwrap();
        assert!(!repo_is_missing(&no_repo, repo_str));
        std::fs::remove_dir_all(repo.join("keys")).unwrap();
        std::fs::write(repo.join("config"), "x").unwrap();
        assert!(!repo_is_missing(&no_repo, repo_str));

        assert!(repo_is_missing(&no_repo, "sftp:backup@host:/srv/restic"));
        assert!(!repo_is_missing(&wrong_password, "sftp:backup@host:/srv/restic"));
    }

    #[tokio::test]
    #[ignore = "needs restic (cargo test -- --ignored)"]
    async fn a_wrong_password_is_reported_and_a_missing_repository_created() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let repo_str = repo.to_str().unwrap();
        let env = |password: &str| {
            vec![("RESTIC_PASSWORD", password.to_string()), ("RESTIC_REPOSITORY", repo_str.to_string())]
        };
        ensure_repo_at(repo_str, env("right")).await.unwrap();
        assert!(repo.join("config").is_file());
        ensure_repo_at(repo_str, env("right")).await.unwrap();

        let wrong = ensure_repo_at(repo_str, env("wrong")).await.unwrap_err().to_string();
        assert!(wrong.contains("wrong password"), "{wrong}");
        assert!(!wrong.contains("already exists"), "{wrong}");

        std::fs::remove_file(repo.join("config")).unwrap();
        let damaged = ensure_repo_at(repo_str, env("right")).await.unwrap_err().to_string();
        assert!(damaged.contains("unable to open config file"), "{damaged}");
        assert!(!repo.join("config").exists());
    }

    #[tokio::test]
    #[ignore = "needs restic (cargo test -- --ignored)"]
    async fn only_the_newest_backups_are_kept_and_never_none_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, data) = (dir.path().join("repo"), dir.path().join("data"));
        std::fs::create_dir(&data).unwrap();
        let repo_str = repo.to_str().unwrap().to_string();
        let env = vec![("RESTIC_PASSWORD", "x".to_string()), ("RESTIC_REPOSITORY", repo_str.clone())];
        ensure_repo_at(&repo_str, env.clone()).await.unwrap();
        let keep = retention(&Schedule { enabled: true, keep: 3, ..Default::default() });
        assert!(!make_room(&env, &keep).await.unwrap(), "nothing is removed while there is no complete backup");

        let mut summary = None;
        for n in 0..5 {
            std::fs::write(data.join("file"), format!("version {n}")).unwrap();
            let args = backup_args(&[data.to_str().unwrap().into()], true);
            let code = exec::run_streaming_envs("restic", args, env.clone(), |l| summary = parse_summary(l).or(summary.take()))
                .await
                .unwrap();
            assert_eq!(code, 0);
        }
        assert_eq!(summary.unwrap().total_bytes_processed, 9);
        let list = || async { exec::run_envs("restic", ["snapshots", "--json"], env.clone()).await.unwrap().stdout };
        let count = |text: &str| serde_json::from_str::<Vec<serde_json::Value>>(text).unwrap().len();
        let newest = newest_complete(&list().await).unwrap();
        assert!(make_room(&env, &keep).await.unwrap());
        let left = list().await;
        assert_eq!((count(&left), newest_complete(&left).unwrap()), (3, newest));

        exec::run_envs("restic", backup_args(&[data.to_str().unwrap().into()], false), env.clone()).await.unwrap();
        assert!(!make_room(&env, &keep).await.unwrap(), "an incomplete backup must not push out complete ones");
        assert_eq!(count(&list().await), 4);

        std::fs::write(repo.join("data/00").join("0".repeat(64)), "left behind by a backup that was stopped").unwrap();
        give_space_back(&env).await.unwrap();
        assert!(!repo.join("data/00").join("0".repeat(64)).exists());
        assert_eq!(count(&list().await), 4);
        exec::run_envs("restic", ["check"], env.clone()).await.unwrap();
        assert!(folder_size(&repo).await.unwrap() > 1000);
    }
}

pub(crate) async fn forget_all(state: &AppState) -> AgentResult<usize> {
    if state.tasks.any_live_with_prefix("backups.") {
        return Err(AgentError::Conflict("a backup or restore is running".into()));
    }
    if !is_repo_initialized(state).await? {
        return Ok(0);
    }
    let _alone = REPOSITORY.lock().await;
    remove_stale_locks(&state.config).await;
    let out = exec::run_envs("restic", ["snapshots", "--json"], repo_env(state)).await?;
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&out.stdout).unwrap_or_default();
    let ids: Vec<String> = parsed
        .iter()
        .filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(String::from))
        .filter(|id| id.chars().all(|c| c.is_ascii_hexdigit()))
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let mut args: Vec<&str> = vec!["forget", "--prune"];
    args.extend(ids.iter().map(|s| s.as_str()));
    exec::run_envs("restic", args, repo_env(state)).await?;
    Ok(ids.len())
}
