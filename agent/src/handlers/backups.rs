use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::TaskAccepted;
use crate::state::AppState;
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Snapshot {
    pub id: String,
    pub time: String,
    pub paths: Vec<String>,
    pub hostname: String,
    #[serde(skip)]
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
    let task = state.tasks.create_alone("backups.run", &["backups.", "snapshots.", super::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    let cfg = state.config.clone();
    let panel_db = state.panel_db.clone();
    tokio::spawn(async move {
        task.start();
        if let Err(e) = ensure_repo(&cfg).await {
            task.log(format!("cannot open the backup repository: {e}"));
            task.finish(false);
            return;
        }
        if adopt_old_dump_root(std::path::Path::new(OLD_DUMP_ROOT), std::path::Path::new(DUMP_ROOT)).await {
            task.log(format!("moved {OLD_DUMP_ROOT} to {DUMP_ROOT}: database dumps are written there now"));
        }
        let mut problems: Vec<String> = Vec::new();
        if let Err(e) = dump_mariadb(&task).await {
            problems.push(format!("MariaDB dump failed: {e}"));
        }
        let mut warnings: Vec<String> = Vec::new();
        match dump_postgres(&task).await {
            Ok(None) => {}
            Ok(Some(warning)) => warnings.push(warning),
            Err(e) => problems.push(format!("PostgreSQL dump failed: {e}")),
        }
        if let Err(e) = dump_panel_db(&panel_db, &task).await {
            problems.push(format!("panel.db copy failed: {e}"));
        }
        for p in problems.iter().chain(&warnings) {
            task.log(p.clone());
        }
        let dumps_ok = problems.is_empty();
        problems.extend(warnings);
        let paths: Vec<String> = req.paths.clone().unwrap_or_else(default_backup_paths);
        let mut args: Vec<String> = vec!["backup".into(), "--json".into()];
        if !dumps_ok {
            args.extend(["--tag".into(), INCOMPLETE_TAG.into()]);
        }
        for exclude in BACKUP_EXCLUDES {
            args.push(format!("--exclude={exclude}"));
        }
        for p in &paths { args.push(p.clone()); }
        let env = repo_env_owned(&cfg);
        let env_refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut status = StatusThrottle::default();
        let code = exec::run_streaming_envs("restic", args.iter().map(|s| s.as_str()), env_refs, |line| {
            if status.keep(line, std::time::Instant::now()) {
                task.log(line.to_string());
            }
        })
        .await
        .unwrap_or(-1);
        if code == 3 {
            problems.push(
                "restic could not read some files, so this snapshot is incomplete (see its error lines above)"
                    .to_string(),
            );
        } else if code != 0 {
            task.log(format!("restic backup failed (exit {code})"));
            task.finish(false);
            return;
        }
        if dumps_ok && paths.iter().any(|p| p == DUMP_ROOT) && remove_old_dump_root().await {
            task.log(format!(
                "removed {OLD_DUMP_ROOT}: database dumps are written to {DUMP_ROOT} now"
            ));
        }
        let Some(forget) = prune_args(dumps_ok) else {
            task.log("old backups are all kept: this one has no complete database dump");
            task.log(format!("backup finished with problems: {}", problems.join("; ")));
            task.finish(false);
            return;
        };
        if paths.iter().any(|p| p == DUMP_ROOT) {
            if let Err(e) = forget_incomplete(&cfg, &task).await {
                problems.push(format!("older backups without a database dump could not be removed: {e}"));
            }
        }
        task.log(format!("restic {}", forget.join(" ")));
        let env_refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let prune_code = exec::run_streaming_envs("restic", forget, env_refs, |line| {
            task.log(line.to_string());
        })
        .await
        .unwrap_or(-1);
        if prune_code != 0 {
            problems.push(format!("restic forget/prune failed (exit {prune_code}); old snapshots were kept"));
        }
        if problems.is_empty() {
            task.finish(true);
        } else {
            task.log(format!("backup finished with problems: {}", problems.join("; ")));
            task.finish(false);
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

async fn forget_incomplete(cfg: &crate::config::Config, task: &crate::ipc::tasks::TaskHandle) -> AgentResult<()> {
    let out = exec::run_envs("restic", ["snapshots", "--json", "--tag", INCOMPLETE_TAG], repo_env_from_cfg(cfg)).await?;
    let ids = incomplete_ids(&out.stdout);
    if ids.is_empty() {
        return Ok(());
    }
    let args: Vec<&str> = std::iter::once("forget").chain(ids.iter().map(String::as_str)).collect();
    exec::run_envs("restic", args, repo_env_from_cfg(cfg)).await?;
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

fn prune_args(dumps_ok: bool) -> Option<Vec<&'static str>> {
    dumps_ok.then(|| [&["forget"], RETENTION, &["--prune"]].concat())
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

async fn dump_postgres(task: &crate::ipc::tasks::TaskHandle) -> AgentResult<Option<String>> {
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
    exec::run(
        "sh",
        [
            "-c",
            r#"umask 077 && runuser -u postgres -- pg_dumpall > "$1""#,
            "pg-dump",
            target.as_str(),
        ],
    )
    .await
    .map(|_| None)
}

async fn dump_panel_db(
    panel_db: &crate::db::PanelDb,
    task: &crate::ipc::tasks::TaskHandle,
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

const STALE_AFTER_DAYS: i64 = 3;
const AGE_KEY: &str = "backup.age";
const AGE_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
const AGE_CHECK_FIRST: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn backed_up_until(snapshots: &[Snapshot]) -> Option<chrono::DateTime<chrono::Utc>> {
    let taken = |incomplete: bool| {
        snapshots
            .iter()
            .filter(move |s| s.incomplete == incomplete)
            .filter_map(|s| chrono::DateTime::parse_from_rfc3339(&s.time).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
    };
    taken(false).max().or_else(|| taken(true).min())
}

fn stale_days(newest: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    let days = (now - newest).num_days();
    (days >= STALE_AFTER_DAYS).then_some(days)
}

pub async fn age_loop(state: AppState) {
    tokio::time::sleep(AGE_CHECK_FIRST).await;
    loop {
        if let Ok(Json(snapshots)) = list(State(state.clone())).await {
            report_age(&state.panel_db, backed_up_until(&snapshots), chrono::Utc::now());
        }
        tokio::time::sleep(AGE_CHECK_EVERY).await;
    }
}

fn report_age(
    db: &crate::db::PanelDb,
    newest: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) {
    match newest.and_then(|t| stale_days(t, now)) {
        Some(days) => crate::notify::backup_stale(db, AGE_KEY, days),
        None => crate::notify::resolved(db, AGE_KEY),
    }
}

async fn remove_stale_locks(cfg: &crate::config::Config) {
    let _ = exec::run_envs("restic", ["unlock"], repo_env_from_cfg(cfg)).await;
}

async fn ensure_repo(cfg: &crate::config::Config) -> AgentResult<()> {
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

async fn dump_mariadb(task: &crate::ipc::tasks::TaskHandle) -> AgentResult<()> {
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

fn repo_env_from_cfg(cfg: &crate::config::Config) -> Vec<(&'static str, String)> {
    vec![
        ("RESTIC_PASSWORD", cfg.restic_password.clone()),
        ("RESTIC_REPOSITORY", cfg.restic_repository.clone()),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        exec, incomplete_ids, mariadb_dump_args, backed_up_until, postgres_installed, prune_args, stopped_postgres, repo_exists, report_age, stale_days, Snapshot,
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
        assert_eq!(prune_args(false), None);
        let args = prune_args(true).unwrap();
        assert_eq!((args[0], args[args.len() - 1]), ("forget", "--prune"));
        assert!(args.contains(&"--keep-daily"));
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
    fn the_backed_up_until_decides_whether_backups_are_old() {
        let at = |time: &str| Snapshot { id: "a".into(), time: time.into(), paths: vec![], hostname: "h".into(), incomplete: false };
        let newest = backed_up_until(&[
            at("2026-01-02T03:04:05.123456789+02:00"),
            at("2026-01-05T00:00:00Z"),
            at("not a time"),
            at("2026-01-01T00:00:00Z"),
        ])
        .unwrap();
        assert_eq!(newest.to_rfc3339(), "2026-01-05T00:00:00+00:00");
        assert_eq!(backed_up_until(&[]), None);
        assert_eq!(stale_days(newest, newest + chrono::Duration::hours(71)), None);
        assert_eq!(stale_days(newest, newest + chrono::Duration::hours(72)), Some(3));
    }

    #[test]
    fn a_backup_without_a_database_dump_does_not_count_as_the_newest_owner_2026_12_23() {
        let at = |time: &str, incomplete| Snapshot {
            id: "a".into(),
            time: time.into(),
            paths: vec![],
            hostname: "h".into(),
            incomplete,
        };
        let newest = backed_up_until(&[at("2026-01-02T00:00:00Z", false), at("2026-01-09T00:00:00Z", true)]).unwrap();
        assert_eq!(newest.to_rfc3339(), "2026-01-02T00:00:00+00:00");
        let only_incomplete = [at("2026-01-09T00:00:00Z", true), at("2026-01-06T00:00:00Z", true)];
        assert_eq!(backed_up_until(&only_incomplete).unwrap().to_rfc3339(), "2026-01-06T00:00:00+00:00");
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
    fn an_old_backup_is_reported_once_until_there_is_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::PanelDb::open(&dir.path().join("panel.db")).unwrap();
        crate::notify::ensure_schema(&db).unwrap();
        let marked = || -> i64 {
            db.with(|c| c.query_row("SELECT count(*) FROM notify_state", [], |r| r.get(0))).unwrap()
        };
        let now = chrono::Utc::now();
        report_age(&db, None, now);
        assert_eq!(marked(), 0, "a server without backups is not reported");
        report_age(&db, Some(now - chrono::Duration::days(9)), now);
        report_age(&db, Some(now - chrono::Duration::days(10)), now);
        assert_eq!(marked(), 1);
        report_age(&db, Some(now), now);
        assert_eq!(marked(), 0);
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
}

pub(crate) async fn forget_all(state: &AppState) -> AgentResult<usize> {
    if state.tasks.any_live_with_prefix("backups.") {
        return Err(AgentError::Conflict("a backup or restore is running".into()));
    }
    if !is_repo_initialized(state).await? {
        return Ok(0);
    }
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
