use super::archive;
use super::format::{self, Manifest, OpenError};
use super::merge;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::tasks::TaskHandle;
use crate::state::AppState;
use axum::extract::{Path as AxPath, State};
use axum::Json;
use mysql_async::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const IMPORT_DIR: &str = "/var/lib/vps-panel-import";

#[derive(Deserialize)]
pub struct PreflightReq {
    pub name: String,
    pub passphrase: String,
}

#[derive(Deserialize)]
pub struct ImportReq {
    pub name: String,
    pub passphrase: String,
    #[serde(default)]
    pub replaces_old: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Check {
    pub id: &'static str,
    pub level: &'static str,
    pub message: String,
}

#[derive(Serialize)]
pub struct Preflight {
    pub manifest: Manifest,
    pub checks: Vec<Check>,
    pub can_import: bool,
    pub resumable: bool,
    pub done_steps: Vec<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Owners {
    #[default]
    Old,
    Marked,
    Set,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
struct Journal {
    snapshot: String,
    started_at: String,
    done: Vec<String>,
    created_dbs: Vec<String>,
    created_pg_dbs: Vec<String>,
    restored_pg_dbs: Vec<String>,
    created_users: Vec<String>,
    placed: Vec<String>,
    uid_names: BTreeMap<u32, String>,
    gid_names: BTreeMap<u32, String>,
    owners: Owners,
    zone_ids: Vec<i64>,
    zones: Vec<String>,
    merged_schemas: Vec<String>,
    emptied: Vec<String>,
    replaced: Vec<String>,
    mail_domain_ids: Vec<i64>,
    own_zone: Option<SavedZone>,
    own_host_kept: bool,
    new_db_accounts: Option<Vec<String>>,
    discarding: bool,
    notes: Vec<String>,
    finished: bool,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub(crate) struct SavedZone {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub records: Vec<ZoneRecord>,
    pub meta: Vec<(Option<String>, Option<String>)>,
    pub keys: Vec<ZoneKey>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub(crate) struct ZoneRecord {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub content: Option<String>,
    pub ttl: Option<i64>,
    pub prio: Option<i64>,
    pub disabled: Option<i64>,
    pub auth: Option<i64>,
}

pub(crate) type ZoneRecordRow = (Option<String>, Option<String>, Option<String>, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

pub(crate) type CryptoKeyRow = (i64, Option<i64>, Option<i64>, Option<String>);

impl From<ZoneRecordRow> for ZoneRecord {
    fn from((name, kind, content, ttl, prio, disabled, auth): ZoneRecordRow) -> Self {
        ZoneRecord { name, kind, content, ttl, prio, disabled, auth }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub(crate) struct ZoneKey {
    pub flags: i64,
    pub active: Option<i64>,
    pub published: Option<i64>,
    pub content: Option<String>,
}

fn staging(stem: &str) -> PathBuf {
    Path::new(IMPORT_DIR).join(stem)
}

fn journal_path(stem: &str) -> PathBuf {
    staging(stem).join("journal.json")
}

async fn load_journal(stem: &str) -> Option<Journal> {
    let bytes = tokio::fs::read(journal_path(stem)).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) async fn unfinished(stem: &str) -> bool {
    load_journal(stem).await.is_some_and(|j| !j.finished)
}

async fn save_journal(j: &Journal) -> AgentResult<()> {
    crate::fs_atomic::write(&journal_path(&j.snapshot), &serde_json::to_vec_pretty(j).unwrap_or_default(), 0o600).await
}

async fn locate(stem: &str) -> AgentResult<PathBuf> {
    if !format::is_valid_stem(stem) {
        return Err(AgentError::Invalid("not a snapshot name".into()));
    }
    for dir in [format::SNAPSHOT_DIR, format::INCOMING_DIR] {
        let p = Path::new(dir).join(format::file_name(stem));
        if tokio::fs::symlink_metadata(&p).await.is_ok_and(|m| m.is_file()) {
            return Ok(p);
        }
    }
    Err(AgentError::NotFound)
}

fn open_error(e: OpenError) -> AgentError {
    match e {
        OpenError::Io(e) => AgentError::Io(e),
        other => AgentError::Invalid(other.to_string()),
    }
}

async fn read_manifest(path: &Path, passphrase: &str) -> AgentResult<Manifest> {
    let p = path.to_path_buf();
    let pass = passphrase.to_string();
    tokio::task::spawn_blocking(move || archive::read_manifest(&p, &pass))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("manifest: {e}")))?
        .map_err(open_error)
}

pub async fn preflight(State(state): State<AppState>, Json(req): Json<PreflightReq>) -> AgentResult<Json<Preflight>> {
    let path = locate(&req.name).await?;
    let manifest = read_manifest(&path, &req.passphrase).await?;
    let journal = load_journal(&req.name).await.filter(|j| !j.finished);
    let size = tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
    let mut checks = checks(&state, &manifest, journal.is_some(), size).await;
    if journal.as_ref().is_some_and(|j| j.discarding) {
        checks.push(discard_stopped());
    }
    let can_import = !checks.iter().any(|c| c.level == "block");
    Ok(Json(Preflight {
        manifest,
        can_import,
        resumable: journal.is_some(),
        done_steps: journal.map(|j| j.done).unwrap_or_default(),
        checks,
    }))
}

fn discard_stopped() -> Check {
    Check {
        id: "discard",
        level: "block",
        message: "A Discard of this import could not put everything back and stopped: discard it again.".into(),
    }
}

async fn checks(state: &AppState, m: &Manifest, resuming: bool, file_size: u64) -> Vec<Check> {
    let mut out = Vec::new();
    let mut push = |id: &'static str, level: &'static str, message: String| out.push(Check { id, level, message });

    if m.format > format::FORMAT {
        push("format", "block", format!("The snapshot is in format {}, newer than this panel reads; update this panel first.", m.format));
    } else {
        push("format", "ok", format!("Format {} (this panel reads up to {}).", m.format, format::FORMAT));
    }
    if m.panel.commit.is_empty() {
        push("version", "warn", "The snapshot does not say which panel version made it.".into());
    } else if super::pull::knows_commit(&m.panel.commit).await {
        push("version", "ok", "This panel is the same version as the one that made the snapshot, or newer.".into());
    } else {
        push(
            "version",
            "block",
            format!(
                "This panel is older than the one that made the snapshot (it does not have commit {}). Update this panel first (the Update button), then import.",
                &m.panel.commit[..m.panel.commit.len().min(12)]
            ),
        );
    }
    if m.panel.dirty {
        push("version-local", "warn", "The old panel had local changes to its code; the import may not know all of them.".into());
    }
    let here = super::inventory::gather_platform().await;
    if !m.platform.arch.is_empty() && m.platform.arch != here.arch {
        push(
            "arch",
            "warn",
            format!("The old server is {} and this one {}: apps with compiled parts need a redeploy after the import.", m.platform.arch, here.arch),
        );
    }
    if m.platform.os_version != here.os_version && !m.platform.os_version.is_empty() {
        push("os", "warn", format!("The old server ran {} {}, this one {} {}.", m.platform.os, m.platform.os_version, here.os, here.os_version));
    }

    if resuming {
        push("empty", "ok", "An earlier import of this snapshot stopped part way; importing continues it.".into());
    } else {
        let busy = occupied(state).await;
        if busy.is_empty() {
            push("empty", "ok", "This panel hosts nothing yet.".into());
        } else {
            push(
                "empty",
                "block",
                format!(
                    "The import replaces what a server hosts, so it only runs on a freshly installed panel. This one already has: {}.",
                    busy.join(", ")
                ),
            );
        }
    }

    let files: u64 = m.sections.iter().map(|s| s.est_bytes).sum();
    let need = files + 2 * file_size + 2 * 1024 * 1024 * 1024;
    let free = crate::handlers::files::available_bytes(Path::new("/var/lib"));
    match free {
        Some(f) if f < need => push(
            "disk",
            "block",
            format!(
                "Not enough free disk space: about {} is needed and {} is free.",
                super::export::human(need),
                super::export::human(f)
            ),
        ),
        Some(f) => push("disk", "ok", format!("{} free, about {} needed.", super::export::human(f), super::export::human(need))),
        None => push("disk", "warn", "Free disk space could not be read.".into()),
    }
    if !m.inventory.containers.is_empty() || !m.inventory.docker_volumes.is_empty() {
        push("docker", "ok", "Docker is installed if it is not yet, and its containers and volumes are brought back.".into());
    }
    if m.inventory.tailscale {
        push("tailscale", "warn", "Tailscale is installed, but this server has to log in to it once (Apps > Tailscale).".into());
    }
    if !m.inventory.foreign_services.is_empty() {
        push(
            "services",
            "warn",
            format!(
                "Not moved: {}. These services were set up by hand on the old server (not by the panel or a package), so their program, settings and data have to be moved by hand.",
                m.inventory.foreign_services.join(", ")
            ),
        );
    }
    out
}

async fn occupied(state: &AppState) -> Vec<String> {
    let mut busy = Vec::new();
    let counts = state.panel_db.with(|c| {
        let n = |t: &str| c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap_or(0);
        Ok((n("apps"), n("sites"), n("redirects")))
    });
    if let Ok((apps, sites, redirects)) = counts {
        if apps > 0 {
            busy.push(format!("{apps} app(s)"));
        }
        if sites > 0 {
            busy.push(format!("{sites} site(s)"));
        }
        if redirects > 0 {
            busy.push(format!("{redirects} redirect(s)"));
        }
    }
    if let Ok(mut rd) = tokio::fs::read_dir("/srv/apps").await {
        while let Ok(Some(e)) = rd.next_entry().await {
            if !e.file_name().to_string_lossy().starts_with('.') {
                busy.push("files in /srv/apps".into());
                break;
            }
        }
    }
    if let Ok(mut conn) = state.mariadb.pool().get_conn().await {
        let mail: u64 = conn.query_first("SELECT COUNT(*) FROM mail.virtual_domains").await.ok().flatten().unwrap_or(0);
        if mail > 0 {
            busy.push(format!("{mail} mail domain(s)"));
        }
        let dbs: Vec<String> = conn.query("SHOW DATABASES").await.unwrap_or_default();
        let own: Vec<String> = dbs
            .into_iter()
            .filter(|d| !crate::handlers::databases::is_reserved_db(d) && !d.starts_with("vpsnap_"))
            .collect();
        if !own.is_empty() {
            busy.push(format!("database(s) {}", own.join(", ")));
        }
        let panel_host = crate::server_ip::panel_host_now(&state.config.panel_host).await.to_lowercase();
        let zones: Vec<String> = conn.query("SELECT name FROM pdns.domains").await.unwrap_or_default();
        let foreign: Vec<String> = zones
            .into_iter()
            .filter(|z| {
                let z = z.to_lowercase();
                !(panel_host == z || panel_host.ends_with(&format!(".{z}")))
            })
            .collect();
        if !foreign.is_empty() {
            busy.push(format!("DNS zone(s) {}", foreign.join(", ")));
        }
    }
    busy
}

pub async fn start(State(state): State<AppState>, Json(req): Json<ImportReq>) -> AgentResult<Json<crate::ipc::TaskAccepted>> {
    super::export::refuse_overlap(&state)?;
    let path = locate(&req.name).await?;
    let manifest = read_manifest(&path, &req.passphrase).await?;
    let journal = load_journal(&req.name).await.filter(|j| !j.finished);
    if journal.as_ref().is_some_and(|j| j.discarding) {
        return Err(AgentError::Conflict(discard_stopped().message));
    }
    let size = tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
    let blocks: Vec<String> = checks(&state, &manifest, journal.is_some(), size)
        .await
        .into_iter()
        .filter(|c| c.level == "block")
        .map(|c| c.message)
        .collect();
    if !blocks.is_empty() {
        return Err(AgentError::Conflict(blocks.join(" ")));
    }
    crate::fs_atomic::ensure_dir(Path::new(IMPORT_DIR), 0o700).await?;
    crate::fs_atomic::chmod(Path::new(IMPORT_DIR), 0o700).await?;
    crate::fs_atomic::chown_blocking(Path::new(IMPORT_DIR), 0, 0)?;
    crate::fs_atomic::ensure_dir(&staging(&req.name), 0o700).await?;
    let task = state.tasks.create_alone("snapshots.import", &["backups.", "snapshots.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    let mut journal = journal.unwrap_or_else(|| Journal {
        snapshot: req.name.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        ..Default::default()
    });
    tokio::spawn(async move {
        task.start();
        let outcome = run(&state, &req, &manifest, &path, &mut journal, &task).await;
        match outcome {
            Ok(()) => {
                task.log("the import is done; the panel restarts in a few seconds and asks you to sign in with the old server's login");
                task.finish(true);
                let _ = exec::run(
                    "systemd-run",
                    [
                        "--on-active=5",
                        "--collect",
                        "--unit=vps-panel-after-import",
                        "systemctl",
                        "restart",
                        "vps-panel-agent",
                        "vps-panel",
                    ],
                )
                .await;
            }
            Err(e) => {
                let _ = save_journal(&journal).await;
                task.log(format!(
                    "the import stopped: {e}. Import the snapshot again to continue from here, or discard what was imported."
                ));
                task.finish(false);
            }
        }
    });
    Ok(Json(crate::ipc::TaskAccepted { task_id }))
}

const STEPS: &[&str] = &[
    "unpack", "packages", "accounts", "files", "panel-a", "mariadb", "dns-mail", "postgres", "docker", "services",
    "settings", "panel-b",
];

async fn run(
    state: &AppState,
    req: &ImportReq,
    m: &Manifest,
    file: &Path,
    j: &mut Journal,
    task: &TaskHandle,
) -> AgentResult<()> {
    let stage = staging(&req.name);
    task.log(format!(
        "importing {} made on {} ({})",
        req.name, m.source.panel_host, m.created_at
    ));
    for step in STEPS {
        if j.done.iter().any(|d| d == step) {
            task.log(format!("[{step}] done earlier"));
            continue;
        }
        task.log(format!("[{step}]"));
        match *step {
            "unpack" => step_unpack(file, &req.passphrase, &stage, j, task).await?,
            "packages" => step_packages(state, &stage, task).await?,
            "accounts" => step_accounts(&stage, j, task).await?,
            "files" => step_files(state, &stage, j, task).await?,
            "panel-a" => {
                let before = stage.join("panel-before.db");
                if !before.exists() {
                    let target = before.to_string_lossy().into_owned();
                    state
                        .panel_db
                        .with(|c| c.execute("VACUUM INTO ?1", rusqlite::params![target]).map(|_| ()))?;
                }
                let db = stage.join("panel/panel.db");
                let done = state.panel_db.with(|c| merge::merge_panel_part_a(c, &db))?;
                task.log(format!("panel records: {}", done.join(", ")));
            }
            "mariadb" => step_mariadb(state, m, &stage, j, task).await?,
            "dns-mail" => step_dns_mail(state, m, &stage, j, task).await?,
            "postgres" => step_postgres(state, m, &stage, j, task).await?,
            "docker" => step_docker(state, &stage, j, task).await?,
            "services" => step_services(state, &stage, j, task).await?,
            "settings" => step_settings(state, &stage, j, task).await?,
            "panel-b" => step_panel_b(state, &stage, req.replaces_old, task).await?,
            _ => {}
        }
        j.done.push(step.to_string());
        save_journal(j).await?;
    }
    j.finished = true;
    save_journal(j).await?;
    summary(m, j, task);
    let _ = tokio::fs::remove_dir_all(&stage).await;
    Ok(())
}

fn summary(m: &Manifest, j: &Journal, task: &TaskHandle) {
    task.log("--- still to do by hand ---");
    task.log(format!(
        "1. Point DNS at this server: at the domain registrar, the name servers' glue records ({}) and any records hosted elsewhere get this server's IP addresses.",
        if m.source.ipv4.is_some() { "they named the old server's address" } else { "check them" }
    ));
    task.log("2. Reverse DNS (PTR) for this server's IPs, at this server's provider, to the panel's host name (mail delivery needs it).");
    task.log(format!(
        "3. When DNS points here, take over the old panel host name {} under Settings > Panel hostname.",
        m.source.panel_host
    ));
    task.log("4. Mail and app data written on the old server after the snapshot was made is not here: stop the old server's apps and mail first, or make a new snapshot.");
    task.log("5. SSH host keys are this server's own: clients that knew the old server warn once (ssh-keygen -R <name>).");
    task.log("6. Delete the snapshot file on both servers when you are done: it holds every password and key.");
    if !m.inventory.foreign_services.is_empty() {
        task.log(format!(
            "7. Services set up by hand on the old server were not moved: {} (their program, settings, data and system user).",
            m.inventory.foreign_services.join(", ")
        ));
    }
    for n in &j.notes {
        task.log(format!("note: {n}"));
    }
}

async fn step_unpack(file: &Path, passphrase: &str, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    for sub in ["fs", "db", "panel", "system"] {
        let _ = tokio::fs::remove_dir_all(stage.join(sub)).await;
    }
    let file = file.to_path_buf();
    let stage2 = stage.to_path_buf();
    let pass = passphrase.to_string();
    let (users, groups, warnings) = tokio::task::spawn_blocking(move || unpack(&file, &pass, &stage2))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("unpack: {e}")))??;
    j.uid_names = users;
    j.gid_names = groups;
    let roots: Vec<String> = manifest_roots(stage);
    let stage3 = stage.to_path_buf();
    let fixed = tokio::task::spawn_blocking(move || normalize_implicit_dirs(&stage3.join("fs"), &roots))
        .await
        .unwrap_or(0);
    if fixed > 0 {
        task.log(format!("{fixed} parent folder(s) without an entry of their own set to 0755 root"));
    }
    for w in warnings.iter().take(20) {
        task.log(format!("  {w}"));
    }
    task.log("unpacked and checked");
    Ok(())
}

type Unpacked = (BTreeMap<u32, String>, BTreeMap<u32, String>, Vec<String>);

fn manifest_roots(stage: &Path) -> Vec<String> {
    let m: Manifest = std::fs::read(stage.join(format::MANIFEST))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    m.sections.into_iter().flat_map(|s| s.paths).collect()
}

fn normalize_implicit_dirs(fs_root: &Path, roots: &[String]) -> usize {
    use std::os::unix::fs::PermissionsExt;
    let within_root = |p: &Path| roots.iter().any(|r| p.starts_with(r));
    let mut seen = std::collections::HashSet::new();
    let mut fixed = 0;
    for r in roots {
        let mut a = Path::new(r).parent();
        while let Some(anc) = a {
            if anc == Path::new("/") || within_root(anc) {
                break;
            }
            if seen.insert(anc.to_path_buf()) {
                let staged = fs_root.join(anc.strip_prefix("/").unwrap_or(anc));
                if std::fs::symlink_metadata(&staged).is_ok_and(|m| m.is_dir()) {
                    let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
                    let _ = std::os::unix::fs::chown(&staged, Some(0), Some(0));
                    fixed += 1;
                }
            }
            a = anc.parent();
        }
    }
    fixed
}

fn unpack(file: &Path, passphrase: &str, stage: &Path) -> AgentResult<Unpacked> {
    let f = std::fs::File::open(file)?;
    let mut ar = archive::open(BufReader::with_capacity(256 * 1024, f), passphrase).map_err(open_error)?;
    ar.set_preserve_permissions(true);
    ar.set_preserve_ownerships(true);
    ar.set_unpack_xattrs(false);
    ar.set_overwrite(true);
    let mut users = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let mut index: Option<format::Index> = None;
    let mut first = true;
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let name = path.to_string_lossy().into_owned();
        if first {
            first = false;
            if name != format::MANIFEST {
                return Err(AgentError::Invalid("not a server snapshot (no manifest first)".into()));
            }
        }
        if name == format::INDEX {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            index = serde_json::from_str(&text).ok();
            continue;
        }
        if name.starts_with("fs/") {
            let h = entry.header();
            if let (Ok(uid), Ok(Some(u))) = (h.uid(), h.username()) {
                users.entry(uid as u32).or_insert_with(|| u.to_string());
            }
            if let (Ok(gid), Ok(Some(g))) = (h.gid(), h.groupname()) {
                groups.entry(gid as u32).or_insert_with(|| g.to_string());
            }
        }
        if !entry.unpack_in(stage)? {
            return Err(AgentError::Invalid(format!("the snapshot holds a path outside its folders: {name}")));
        }
    }
    let index = index.filter(|i| i.completed).ok_or_else(|| {
        AgentError::Invalid("the snapshot is incomplete (no index at its end): the export did not finish".into())
    })?;
    for (entry, want) in &index.entries {
        let got = format::hash_file(&stage.join(entry))?;
        if got.sha256 != want.sha256 {
            return Err(AgentError::Invalid(format!("{entry} does not match its checksum: the snapshot is damaged")));
        }
    }
    Ok((users, groups, index.warnings))
}

fn read_json(path: &Path) -> Value {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

pub(crate) async fn has_cmd(cmd: &str) -> bool {
    exec::run("sh", ["-c", &format!("command -v {cmd}")]).await.is_ok()
}

async fn container_exists(name: &str) -> bool {
    exec::run("docker", ["inspect", "--type=container", name]).await.is_ok()
}

const CONTAINER_RECIPES: &[&str] = &["qdrant", "pgadmin", "phpmyadmin", "roundcube", "n8n"];

fn old_containers(stage: &Path) -> Vec<String> {
    read_json(&stage.join("system/docker.json"))
        .get("containers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get("Name").and_then(Value::as_str).map(|n| n.trim_start_matches('/').to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn install(state: &AppState, slug: &str, task: &TaskHandle) -> AgentResult<()> {
    task.log(format!("installing {slug}"));
    let accepted = crate::handlers::quick_install::run(State(state.clone()), AxPath(slug.to_string())).await?;
    let id = accepted.0.task_id;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        match state.tasks.get(&id) {
            Some(t) if t.status.as_str() == "succeeded" => return Ok(()),
            Some(t) if t.status.as_str() == "failed" => {
                return Err(AgentError::Conflict(format!(
                    "installing {slug} failed (see its task on Tasks); fix it and import again to continue"
                )))
            }
            Some(_) => {}
            None => return Err(AgentError::Conflict(format!("the {slug} install task went missing"))),
        }
    }
}

async fn step_packages(state: &AppState, stage: &Path, task: &TaskHandle) -> AgentResult<()> {
    let docker = read_json(&stage.join("system/docker.json"));
    let containers = old_containers(stage);
    let has_volumes = stage.join("fs/var/lib/docker/volumes").exists();
    let docker_apps = std::fs::read_dir(stage.join("fs/etc/vps-panel/apps"))
        .map(|rd| rd.filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().ends_with(".docker.json")))
        .unwrap_or(false);
    let want_docker = docker.get("installed").and_then(Value::as_bool).unwrap_or(false)
        && (!containers.is_empty() || has_volumes || docker_apps);
    if want_docker && !has_cmd("docker").await {
        install(state, "docker", task).await?;
    }
    if stage.join("db/postgres").exists() && !has_cmd("psql").await {
        install(state, "postgresql", task).await?;
    }
    if stage.join("fs/var/lib/redis").exists() && !has_cmd("redis-server").await {
        install(state, "redis", task).await?;
    }
    let ts = read_json(&stage.join("system/tailscale.json"));
    if ts.get("installed").and_then(Value::as_bool).unwrap_or(false) && !has_cmd("tailscale").await {
        install(state, "tailscale", task).await?;
    }
    for slug in CONTAINER_RECIPES {
        if containers.iter().any(|c| c == slug) && !container_exists(slug).await {
            install(state, slug, task).await?;
        }
    }
    Ok(())
}

pub(crate) async fn user_exists(name: &str) -> bool {
    exec::run("getent", ["passwd", name]).await.is_ok()
}

pub(crate) async fn group_exists(name: &str) -> bool {
    exec::run("getent", ["group", name]).await.is_ok()
}

async fn step_accounts(stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let users = read_json(&stage.join("system/users.json"));
    for u in users.as_array().cloned().unwrap_or_default() {
        let name = u.get("name").and_then(Value::as_str).unwrap_or("");
        if !crate::handlers::system::is_safe_unix_name(name)
            || crate::handlers::system::RESERVED_SYSTEM_USERS.contains(&name)
        {
            j.notes.push(format!("account {name:?} was not made again (not an allowed name)"));
            continue;
        }
        if user_exists(name).await {
            task.log(format!("account {name} is here already"));
            continue;
        }
        let home = u.get("home").and_then(Value::as_str).filter(|h| h.starts_with("/home/")).unwrap_or("");
        let home = if home.is_empty() { format!("/home/{name}") } else { home.to_string() };
        let shell = u.get("shell").and_then(Value::as_str).unwrap_or("/bin/bash");
        let shell = if crate::handlers::system::ALLOWED_SHELLS.contains(&shell) { shell } else { "/bin/bash" };
        exec::run("useradd", ["-M", "-d", home.as_str(), "-s", shell, name]).await?;
        j.created_users.push(name.to_string());
        if let Some(hash) = u.get("password_hash").and_then(Value::as_str) {
            if !hash.contains(':') && !hash.contains('\n') && !hash.is_empty() {
                exec::run("usermod", ["-p", hash, name]).await?;
            }
        }
        for g in u.get("groups").and_then(Value::as_array).cloned().unwrap_or_default() {
            let Some(g) = g.as_str() else { continue };
            if g != name && group_exists(g).await {
                let _ = exec::run("usermod", ["-aG", g, name]).await;
            }
        }
        task.log(format!("account {name} made"));
    }
    Ok(())
}

enum Place {
    Put,
    Skip,
}

fn placement(path: &str, own_panel_host: &str) -> Place {
    const SKIP: &[&str] = &[
        "/etc/postfix",
        "/etc/dovecot",
        "/etc/rspamd",
        "/etc/powerdns",
        "/etc/ufw",
        "/etc/ssh",
        "/etc/sysctl.d",
        "/root/.ssh",
        "/var/lib/docker",
        "/var/lib/redis",
        "/etc/nginx/sites-available/vps-panel.conf",
        "/etc/nginx/sites-enabled/vps-panel.conf",
        "/etc/nginx/vps-panel-access.conf",
        "/etc/vps-panel/installed-commit",
        "/etc/vps-panel/installed-commit.pending",
        "/etc/vps-panel/failed-update",
        "/etc/vps-panel/firewall-set",
        "/etc/vps-panel/panel-vhost.saved",
    ];
    if SKIP.iter().any(|s| path == *s || path.starts_with(&format!("{s}/"))) {
        return Place::Skip;
    }
    if path.starts_with("/etc/fail2ban/jail.d/") {
        return if path.ends_with("zzz-vps-panel-policy.conf") { Place::Put } else { Place::Skip };
    }
    if !own_panel_host.is_empty() && path == format!("/etc/vps-panel/certs/{own_panel_host}") {
        return Place::Skip;
    }
    Place::Put
}

enum Move<'a> {
    Ask(&'a str),
    Aside(&'a str),
    Into(&'a str),
}

#[derive(PartialEq)]
enum Before {
    Unknown,
    New,
    Started,
}

fn place_tree(
    from: &Path,
    to: &Path,
    own_panel_host: &str,
    aside: Option<&Path>,
    record: &mut dyn FnMut(Move) -> std::io::Result<Before>,
) -> std::io::Result<()> {
    let rel = to.to_string_lossy().into_owned();
    if let Place::Skip = placement(&rel, own_panel_host) {
        return Ok(());
    }
    let from_meta = std::fs::symlink_metadata(from)?;
    let to_meta = std::fs::symlink_metadata(to).ok();
    if to_meta.is_some() && record(Move::Ask(&rel))? == Before::Started {
        return remove_any(from);
    }
    match to_meta {
        None => {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            record(Move::Into(&rel))?;
            move_path(from, to)?;
        }
        Some(t) if from_meta.is_dir() && t.is_dir() && !t.file_type().is_symlink() => {
            for e in std::fs::read_dir(from)? {
                let e = e?;
                if !e.file_name().to_string_lossy().starts_with(MOVED) {
                    place_tree(&e.path(), &to.join(e.file_name()), own_panel_host, aside, record)?;
                }
            }
        }
        Some(t) => {
            match aside {
                Some(dir) => {
                    let keep = dir.join(rel.trim_start_matches('/'));
                    if let Some(parent) = keep.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    if record(Move::Aside(&rel))? == Before::Started && std::fs::symlink_metadata(&keep).is_ok() {
                        remove_any(to)?;
                    } else {
                        move_path(to, &keep)?;
                    }
                }
                None if t.is_dir() && !t.file_type().is_symlink() => std::fs::remove_dir_all(to)?,
                None => std::fs::remove_file(to)?,
            }
            record(Move::Into(&rel))?;
            move_path(from, to)?;
        }
    }
    Ok(())
}

fn note_move(m: Move, placed: &mut Vec<String>, replaced: &mut Vec<String>) -> Before {
    let (list, path) = match m {
        Move::Ask(p) if placed.iter().any(|x| x == p) => return Before::Started,
        Move::Ask(_) => return Before::Unknown,
        Move::Aside(p) => (replaced, p),
        Move::Into(p) => (placed, p),
    };
    if list.iter().any(|x| x == path) {
        return Before::Started;
    }
    list.push(path.to_string());
    Before::New
}

async fn fill_from_stage(staged: &Path, live: &Path, key: &str, keep_owner: bool, j: &mut Journal) -> AgentResult<()> {
    if !j.emptied.iter().any(|k| k == key) {
        let live2 = live.to_path_buf();
        tokio::task::spawn_blocking(move || empty_dir(&live2))
            .await
            .map_err(|e| AgentError::Other(anyhow::anyhow!("{key}: {e}")))?;
        j.emptied.push(key.to_string());
        save_journal(j).await?;
    }
    let (staged2, live2) = (staged.to_path_buf(), live.to_path_buf());
    tokio::task::spawn_blocking(move || move_children(&staged2, &live2, keep_owner))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("{key}: {e}")))?
        .map_err(|e| AgentError::Other(anyhow::anyhow!("{key}: {e}")))?;
    Ok(())
}

pub(crate) fn empty_dir(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let _ = if p.is_dir() && !p.is_symlink() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

pub(crate) fn move_children(staged: &Path, live: &Path, keep_owner: bool) -> std::io::Result<usize> {
    std::fs::create_dir_all(live)?;
    if keep_owner {
        let m = std::fs::symlink_metadata(staged)?;
        let _ = std::os::unix::fs::chown(live, Some(m.uid()), Some(m.gid()));
    }
    let mut n = 0;
    for e in std::fs::read_dir(staged)? {
        let e = e?;
        if e.file_name().to_string_lossy().starts_with(MOVED) {
            continue;
        }
        let target = live.join(e.file_name());
        if let Ok(t) = std::fs::symlink_metadata(&target) {
            if t.is_dir() && !t.file_type().is_symlink() {
                std::fs::remove_dir_all(&target)?;
            } else {
                std::fs::remove_file(&target)?;
            }
        }
        move_path(&e.path(), &target)?;
        n += 1;
    }
    std::fs::remove_dir_all(staged)?;
    Ok(n)
}

const MOVED: &str = ".vps-panel-moved-";
const MOVING: &str = ".vps-panel-moving-";

fn beside(path: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| std::io::Error::other(format!("{} has no name", path.display())))?;
    let mut hidden = std::ffi::OsString::from(prefix);
    hidden.push(name);
    Ok(path.with_file_name(hidden))
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn remove_unfinished_move(path: &Path) -> std::io::Result<()> {
    remove_any(&beside(path, MOVING)?)
}

pub(crate) fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(nix::libc::EXDEV) => copy_then_rename(from, to),
        Err(e) => Err(e),
    }
}

fn copy_then_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let part = beside(to, MOVING)?;
    remove_any(&part)?;
    let copied = std::process::Command::new("cp").arg("-a").arg("--").arg(from).arg(&part).status().and_then(|s| {
        if s.success() {
            std::fs::rename(&part, to)
        } else {
            Err(std::io::Error::other(format!("cp -a {} failed", from.display())))
        }
    });
    if let Err(e) = copied {
        let _ = remove_any(&part);
        return Err(e);
    }
    let old = beside(from, MOVED)?;
    let _ = std::fs::rename(from, &old).and_then(|_| remove_any(&old));
    Ok(())
}

fn owner_maps(j: &Journal) -> (HashMap<u32, u32>, HashMap<u32, u32>, Vec<String>) {
    let mut uids = HashMap::new();
    let mut gids = HashMap::new();
    let mut unknown = Vec::new();
    for (uid, name) in &j.uid_names {
        match nix::unistd::User::from_name(name).ok().flatten() {
            Some(u) if u.uid.as_raw() != *uid => {
                uids.insert(*uid, u.uid.as_raw());
            }
            Some(_) => {}
            None => {
                unknown.push(format!("user {name}"));
                uids.insert(*uid, 0);
            }
        }
    }
    for (gid, name) in &j.gid_names {
        match nix::unistd::Group::from_name(name).ok().flatten() {
            Some(g) if g.gid.as_raw() != *gid => {
                gids.insert(*gid, g.gid.as_raw());
            }
            Some(_) => {}
            None => {
                unknown.push(format!("group {name}"));
                gids.insert(*gid, 0);
            }
        }
    }
    (uids, gids, unknown)
}

const OWNER_MARK: u32 = 0x7000_0000;

fn mark_owner(id: u32, ids: &HashMap<u32, u32>) -> Option<u32> {
    ids.get(&id).map(|new| OWNER_MARK + new)
}

fn unmark_owner(id: u32) -> Option<u32> {
    (OWNER_MARK..0x8000_0000).contains(&id).then(|| id - OWNER_MARK)
}

fn change_owners(
    fs_root: &Path,
    own_panel_host: &str,
    uid: &dyn Fn(u32) -> Option<u32>,
    gid: &dyn Fn(u32) -> Option<u32>,
) -> u64 {
    let mut changed = 0;
    let mut stack = vec![fs_root.to_path_buf()];
    while let Some(p) = stack.pop() {
        let live = Path::new("/").join(p.strip_prefix(fs_root).unwrap_or(&p));
        if let Place::Skip = placement(&live.to_string_lossy(), own_panel_host) {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        let nu = uid(m.uid());
        let ng = gid(m.gid());
        if nu.is_some() || ng.is_some() {
            let _ = std::os::unix::fs::lchown(&p, nu, ng);
            changed += 1;
        }
        if m.is_dir() && !m.file_type().is_symlink() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.filter_map(|e| e.ok()).map(|e| e.path()));
            }
        }
    }
    changed
}

fn leave_out_refused_units(fs_root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(units) = std::fs::read_dir(fs_root.join("etc/systemd/system")) else { return out };
    for e in units.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_prefix("vps-app-").and_then(|n| n.strip_suffix(".service")) else { continue };
        let Ok(body) = std::fs::read_to_string(e.path()) else { continue };
        let refused = body
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("ExecStart="))
            .any(|c| crate::validate::clean_exec_start(c).is_err());
        if refused && std::fs::remove_file(e.path()).is_ok() {
            out.push(name.to_string());
        }
    }
    out.sort();
    out
}

async fn step_files(state: &AppState, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let fs_root = stage.join("fs");
    let own_host = crate::server_ip::panel_host_now(&state.config.panel_host).await.to_lowercase();
    if j.uid_names.is_empty() && j.gid_names.is_empty() {
        j.owners = Owners::Set;
    }
    for name in leave_out_refused_units(&fs_root) {
        task.log(format!("app {name}: its start command is not accepted, its service is left out"));
        j.notes.push(format!(
            "app {name}: its service was not installed, because its start command is not one the panel accepts. Deploy it again here."
        ));
    }
    set_staged_owners(&fs_root, &own_host, j, task).await?;
    let mut jj = j.clone();
    let aside = stage.join("replaced");
    let before = j.placed.len();
    let rt = tokio::runtime::Handle::current();
    let (jj, failed) = tokio::task::spawn_blocking(move || {
        let result = (|| -> std::io::Result<()> {
            if !fs_root.exists() {
                return Ok(());
            }
            let mut record = |m: Move| {
                let seen = note_move(m, &mut jj.placed, &mut jj.replaced);
                if seen == Before::New {
                    rt.block_on(save_journal(&jj)).map_err(|e| std::io::Error::other(e.to_string()))?;
                }
                Ok(seen)
            };
            for e in std::fs::read_dir(&fs_root)? {
                let e = e?;
                place_tree(&e.path(), &Path::new("/").join(e.file_name()), &own_host, Some(&aside), &mut record)?;
            }
            Ok(())
        })();
        (jj, result.err())
    })
    .await
    .map_err(|e| AgentError::Other(anyhow::anyhow!("place files: {e}")))?;
    *j = jj;
    task.log(format!("{} paths put in place", j.placed.len() - before));
    if let Some(e) = failed {
        return Err(AgentError::Other(anyhow::anyhow!("putting the files in place: {e}")));
    }
    merge_root_ssh(stage, task).await;
    Ok(())
}

async fn set_staged_owners(fs_root: &Path, own_host: &str, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    if j.owners == Owners::Set {
        return Ok(());
    }
    let (uids, gids, unknown) = owner_maps(j);
    if j.owners == Owners::Old {
        let (root, host) = (fs_root.to_path_buf(), own_host.to_string());
        let n = tokio::task::spawn_blocking(move || {
            change_owners(&root, &host, &|id| mark_owner(id, &uids), &|id| mark_owner(id, &gids))
        })
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("owners: {e}")))?;
        if n > 0 {
            task.log(format!("{n} files get this server's owner of the same name"));
        }
        if !unknown.is_empty() {
            j.notes.push(format!("owners unknown on this server, given to root: {}", unknown.join(", ")));
        }
        j.owners = Owners::Marked;
        save_journal(j).await?;
    }
    let (root, host) = (fs_root.to_path_buf(), own_host.to_string());
    tokio::task::spawn_blocking(move || change_owners(&root, &host, &unmark_owner, &unmark_owner))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("owners: {e}")))?;
    j.owners = Owners::Set;
    save_journal(j).await
}

async fn merge_root_ssh(stage: &Path, task: &TaskHandle) {
    let from = stage.join("fs/root/.ssh");
    let Ok(mut rd) = tokio::fs::read_dir(&from).await else { return };
    let to = Path::new("/root/.ssh");
    let _ = crate::fs_atomic::ensure_dir(to, 0o700).await;
    while let Ok(Some(e)) = rd.next_entry().await {
        let name = e.file_name().to_string_lossy().into_owned();
        let target = to.join(&name);
        match name.as_str() {
            "authorized_keys" | "known_hosts" | "config" => {
                let theirs = tokio::fs::read_to_string(e.path()).await.unwrap_or_default();
                let mut ours = tokio::fs::read_to_string(&target).await.unwrap_or_default();
                let mut added = 0;
                if name == "config" {
                    for block in host_blocks(&theirs) {
                        if !ours.contains(block.lines().next().unwrap_or("")) {
                            if !ours.is_empty() && !ours.ends_with('\n') {
                                ours.push('\n');
                            }
                            ours.push_str(&block);
                            added += 1;
                        }
                    }
                } else {
                    for line in theirs.lines().filter(|l| !l.trim().is_empty()) {
                        if !ours.lines().any(|o| o == line) {
                            if !ours.is_empty() && !ours.ends_with('\n') {
                                ours.push('\n');
                            }
                            ours.push_str(line);
                            ours.push('\n');
                            added += 1;
                        }
                    }
                }
                if added > 0 {
                    let _ = crate::fs_atomic::write(&target, ours.as_bytes(), 0o600).await;
                    task.log(format!("/root/.ssh/{name}: {added} added"));
                }
            }
            _ => {
                let dest = if tokio::fs::metadata(&target).await.is_ok() {
                    to.join(format!("{name}.from-snapshot"))
                } else {
                    target
                };
                if tokio::fs::copy(e.path(), &dest).await.is_ok() {
                    let _ = crate::fs_atomic::chmod(&dest, 0o600).await;
                    let _ = crate::fs_atomic::chown_blocking(&dest, 0, 0);
                }
            }
        }
    }
}

pub(crate) fn host_blocks(config: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    for line in config.lines() {
        if line.trim_start().to_ascii_lowercase().starts_with("host ") {
            blocks.push(String::new());
        }
        if let Some(b) = blocks.last_mut() {
            b.push_str(line);
            b.push('\n');
        }
    }
    blocks
}

pub(crate) async fn mariadb_file(path: &Path, db: Option<&str>) -> AgentResult<()> {
    let p = path.to_string_lossy().into_owned();
    let script = if p.ends_with(".zst") {
        r#"set -o pipefail; zstd -dc "$1" | mariadb --local-infile=0 ${2:+"$2"}"#
    } else {
        r#"mariadb --local-infile=0 ${2:+"$2"} < "$1""#
    };
    exec::run("bash", ["-c", script, "import", p.as_str(), db.unwrap_or("")]).await.map(|_| ())
}

async fn step_mariadb(state: &AppState, m: &Manifest, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let dir = stage.join("db/mariadb");
    if !dir.exists() {
        return Ok(());
    }
    j.created_dbs = m.inventory.mariadb_databases.clone();
    save_journal(j).await?;
    let mut rd = tokio::fs::read_dir(&dir).await?;
    let mut dumps = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.ends_with(".sql.zst") && !n.ends_with(".data.sql.zst") {
            dumps.push(e.path());
        }
    }
    dumps.sort();
    for d in dumps {
        task.log(format!("loading {}", d.file_name().unwrap_or_default().to_string_lossy()));
        mariadb_file(&d, None).await?;
    }
    let users = dir.join("users.sql");
    if users.exists() {
        if j.new_db_accounts.is_none() {
            let sql = tokio::fs::read_to_string(&users).await?;
            let mut conn = state.mariadb.pool().get_conn().await?;
            let here: Vec<(String, String)> = conn.query("SELECT User, Host FROM mysql.user").await?;
            drop(conn);
            j.new_db_accounts = Some(new_accounts(&created_accounts(&sql), &here));
            save_journal(j).await?;
        }
        let (sql, roles) = super::dumps::without_role_grants(&tokio::fs::read_to_string(&users).await?);
        exec::run_with_input("mariadb", ["--local-infile=0"], &sql).await?;
        if roles > 0 {
            j.notes.push("MariaDB roles are not moved: an account that got its access through a role needs that access again".into());
        }
        task.log(format!("{} MariaDB account(s) with their grants", m.inventory.mariadb_users));
    }
    Ok(())
}

async fn step_dns_mail(state: &AppState, m: &Manifest, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let pool = state.mariadb.pool();
    for (schema, live, scratch, sql, parent, children) in [
        (
            "pdns",
            "pdns",
            "vpsnap_pdns",
            crate::handlers::dns::PDNS_SCHEMA,
            "domains",
            &["records", "domainmetadata", "cryptokeys", "comments"][..],
        ),
        ("mail", "mail", "vpsnap_mail", crate::handlers::mail::MAIL_SCHEMA, "virtual_domains", &["virtual_users", "virtual_aliases"][..]),
    ] {
        let data = stage.join(format!("db/mariadb/{schema}.data.sql.zst"));
        if !data.exists() {
            continue;
        }
        if j.merged_schemas.iter().any(|s| s == schema) {
            task.log(format!("{schema}: merged earlier"));
            let mut conn = pool.get_conn().await?;
            conn.query_drop(format!("DROP DATABASE IF EXISTS `{scratch}`")).await?;
            drop(conn);
            if schema == "pdns" {
                keep_own_host(pool, j).await?;
            }
            continue;
        }
        let mut conn = pool.get_conn().await?;
        conn.query_drop(format!("DROP DATABASE IF EXISTS `{scratch}`")).await?;
        conn.query_drop(format!("CREATE DATABASE `{scratch}`")).await?;
        drop(conn);
        exec::run_with_input("mariadb", [scratch], sql).await?;
        mariadb_file(&data, Some(scratch)).await?;
        if schema == "pdns" {
            if let Some(note) = make_way_for_own_zone(state, pool, scratch, j).await? {
                task.log(note);
            }
        }
        let merged = merge::merge_schema(pool, scratch, live, parent, "name", children).await?;
        if schema == "pdns" {
            for (id, zone) in merged.ids.values().zip(&merged.taken) {
                record_zone(j, *id, zone);
            }
        }
        if schema == "mail" {
            j.mail_domain_ids.extend(merged.ids.values().copied());
        }
        let kept: Vec<&String> = merged
            .skipped
            .iter()
            .filter(|n| !(schema == "pdns" && j.zones.iter().any(|z| z.eq_ignore_ascii_case(n))))
            .collect();
        if !kept.is_empty() {
            j.notes.push(format!(
                "{schema}: kept this server's own {}",
                kept.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        j.merged_schemas.push(schema.to_string());
        save_journal(j).await?;
        if schema == "pdns" {
            keep_own_host(pool, j).await?;
        }
        let mut conn = pool.get_conn().await?;
        conn.query_drop(format!("DROP DATABASE IF EXISTS `{scratch}`")).await?;
        task.log(format!(
            "{schema}: {} taken{}",
            merged.taken.len(),
            if merged.skipped.is_empty() { String::new() } else { format!(", {} here already: {}", merged.skipped.len(), merged.skipped.join(", ")) }
        ));
    }

    keep_own_host(pool, j).await?;

    let own = crate::handlers::dns::own_addrs(state).await;
    let old_v4: Vec<String> = m.source.ipv4.iter().cloned().collect();
    match &own.v4 {
        Some(v4) if !j.zone_ids.is_empty() => {
            let n = merge::move_zones_ipv4(pool, &j.zone_ids, &old_v4, v4, chrono::Utc::now()).await?;
            task.log(format!("DNS: {n} record(s) moved to {v4}"));
        }
        Some(_) => {}
        None => j.notes.push("this server's IPv4 address is unknown: the DNS records still name the old server's".into()),
    }
    if let Some(old6) = &m.source.ipv6 {
        let mut own2 = own.clone();
        if !own2.own_v6.contains(old6) {
            own2.own_v6.push(old6.clone());
        }
        own2.own_v4.extend(old_v4.iter().cloned());
        let mut conn = crate::handlers::dns::pdns_conn(state).await?;
        let mut on: Vec<String> = Vec::new();
        for (id, zone) in j.zone_ids.iter().zip(&j.zones) {
            if let Ok((true, _)) = crate::handlers::dns::zone_ipv6_on(&mut conn, *id as u32, zone, &own2.own_v6).await {
                on.push(zone.clone());
            }
        }
        drop(conn);
        if own.v6.is_some() {
            let n = crate::handlers::dns::move_zones_ipv6(state, &on, &own2, || Ok(()), || {}).await?;
            task.log(format!("DNS: IPv6 moved in {n} zone(s)"));
        } else if !on.is_empty() {
            for zone in &on {
                crate::handlers::dns::set_zone_ipv6(state, zone, false, &own2).await?;
            }
            let unpinned = merge::unpin_ipv6_mail(pool).await.unwrap_or(0);
            j.notes.push(format!(
                "this server has no IPv6 address: IPv6 was switched off in {} (Domains > a domain > IPv6 switches it back on once it has one){}",
                on.join(", "),
                if unpinned > 0 { format!("; {unpinned} mail domain(s) pinned to IPv6 send over IPv4 now") } else { String::new() }
            ));
        }
    }
    for zone in &j.zones {
        let _ = exec::run("pdnsutil", ["rectify-zone", zone.as_str()]).await;
    }
    let _ = exec::run("pdns_control", ["rediscover"]).await;
    let _ = exec::run("pdns_control", ["purge"]).await;
    Ok(())
}

async fn make_way_for_own_zone(
    state: &AppState,
    pool: &mysql_async::Pool,
    scratch: &str,
    j: &mut Journal,
) -> AgentResult<Option<String>> {
    let mut conn = pool.get_conn().await?;
    let saved = match j.own_zone.clone() {
        Some(saved) => saved,
        None => {
            let host = crate::server_ip::panel_host_now(&state.config.panel_host).await.to_lowercase();
            if host.is_empty() {
                return Ok(None);
            }
            let live: Vec<(i64, String, String)> = conn.query("SELECT id, name, type FROM pdns.domains").await?;
            let Some((id, name, kind)) = live.into_iter().find(|(_, z, _)| {
                let z = z.to_lowercase();
                host == z || host.ends_with(&format!(".{z}"))
            }) else {
                return Ok(None);
            };
            let theirs: Option<i64> = conn
                .exec_first(format!("SELECT id FROM `{scratch}`.domains WHERE name = ?"), (&name,))
                .await?;
            if theirs.is_none() {
                return Ok(None);
            }
            let rows: Vec<ZoneRecordRow> = conn
                .exec(
                    "SELECT name, type, content, ttl, prio, disabled, auth FROM pdns.records WHERE domain_id = ?",
                    (id,),
                )
                .await?;
            let records = rows.into_iter().map(ZoneRecord::from).collect();
            let meta: Vec<(Option<String>, Option<String>)> = conn
                .exec("SELECT kind, content FROM pdns.domainmetadata WHERE domain_id = ?", (id,))
                .await?;
            let keys: Vec<CryptoKeyRow> = conn
                .exec("SELECT flags, active, published, content FROM pdns.cryptokeys WHERE domain_id = ?", (id,))
                .await?;
            let keys = keys
                .into_iter()
                .map(|(flags, active, published, content)| ZoneKey { flags, active, published, content })
                .collect();
            let saved = SavedZone { id, name, kind, host, records, meta, keys };
            j.own_zone = Some(saved.clone());
            save_journal(j).await?;
            saved
        }
    };
    let id: Option<i64> = conn
        .exec_first("SELECT id FROM pdns.domains WHERE name = ?", (&saved.name,))
        .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    if !is_servers_own_zone(id, &saved, &j.zone_ids) {
        return Ok(None);
    }
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    for t in ["records", "domainmetadata", "cryptokeys", "comments"] {
        tx.exec_drop(format!("DELETE FROM pdns.{t} WHERE domain_id = ?"), (id,)).await?;
    }
    tx.exec_drop("DELETE FROM pdns.domains WHERE id = ?", (id,)).await?;
    tx.commit().await?;
    Ok(Some(format!(
        "pdns: the snapshot's {} takes the place of this server's own; the records for {} stay this server's",
        saved.name, saved.host
    )))
}

async fn keep_own_host(pool: &mysql_async::Pool, j: &mut Journal) -> AgentResult<()> {
    let Some(saved) = j.own_zone.clone() else {
        return Ok(());
    };
    if j.own_host_kept || !j.merged_schemas.iter().any(|s| s == "pdns") {
        return Ok(());
    }
    let mut conn = pool.get_conn().await?;
    let found: Option<i64> = conn
        .exec_first("SELECT id FROM pdns.domains WHERE name = ?", (&saved.name,))
        .await?;
    drop(conn);
    if let Some(id) = found.filter(|id| !is_servers_own_zone(*id, &saved, &j.zone_ids)) {
        if !j.zone_ids.contains(&id) {
            record_zone(j, id, &saved.name);
            save_journal(j).await?;
        }
        keep_own_host_records(pool, id, &saved).await?;
    }
    j.own_host_kept = true;
    save_journal(j).await?;
    Ok(())
}

async fn keep_own_host_records(pool: &mysql_async::Pool, zone_id: i64, saved: &SavedZone) -> AgentResult<()> {
    let ours = own_host_records(saved);
    if ours.is_empty() {
        return Ok(());
    }
    let mut conn = pool.get_conn().await?;
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    for kind in ["A", "AAAA"] {
        if ours.iter().any(|r| r.kind.as_deref() == Some(kind)) {
            tx.exec_drop(
                "DELETE FROM pdns.records WHERE domain_id = ? AND name = ? AND type = ?",
                (zone_id, &saved.host, kind),
            )
            .await?;
        }
    }
    for r in ours.into_iter().cloned() {
        tx.exec_drop(
            "INSERT INTO pdns.records (domain_id, name, type, content, ttl, prio, disabled, auth) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (zone_id, r.name, r.kind, r.content, r.ttl, r.prio, r.disabled.unwrap_or(0), r.auth.unwrap_or(1)),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn own_host_records(saved: &SavedZone) -> Vec<&ZoneRecord> {
    saved
        .records
        .iter()
        .filter(|r| r.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&saved.host)))
        .filter(|r| matches!(r.kind.as_deref(), Some("A" | "AAAA")))
        .collect()
}

fn is_servers_own_zone(found: i64, saved: &SavedZone, taken: &[i64]) -> bool {
    if saved.id != 0 {
        found == saved.id
    } else {
        !taken.contains(&found)
    }
}

fn record_zone(j: &mut Journal, id: i64, zone: &str) {
    match j.zones.iter().position(|z| z.eq_ignore_ascii_case(zone)) {
        Some(at) if at < j.zone_ids.len() => j.zone_ids[at] = id,
        _ => {
            j.zone_ids.push(id);
            j.zones.push(zone.to_string());
        }
    }
}

pub(crate) async fn restore_zone(conn: &mut mysql_async::Conn, saved: &SavedZone) -> AgentResult<()> {
    let here: Option<i64> = conn
        .exec_first("SELECT id FROM pdns.domains WHERE name = ?", (&saved.name,))
        .await?;
    if let Some(id) = here {
        if saved.id == 0 || id == saved.id {
            return Ok(());
        }
    }
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    if let Some(theirs) = here {
        for t in ["records", "domainmetadata", "cryptokeys", "comments"] {
            tx.exec_drop(format!("DELETE FROM pdns.{t} WHERE domain_id = ?"), (theirs,)).await?;
        }
        tx.exec_drop("DELETE FROM pdns.domains WHERE id = ?", (theirs,)).await?;
    }
    tx.exec_drop("INSERT INTO pdns.domains (name, type) VALUES (?, ?)", (&saved.name, &saved.kind))
        .await?;
    let id = tx.last_insert_id().unwrap_or(0);
    for r in saved.records.iter().cloned() {
        tx.exec_drop(
            "INSERT INTO pdns.records (domain_id, name, type, content, ttl, prio, disabled, auth) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (id, r.name, r.kind, r.content, r.ttl, r.prio, r.disabled.unwrap_or(0), r.auth.unwrap_or(1)),
        )
        .await?;
    }
    for (kind, content) in saved.meta.iter().cloned() {
        tx.exec_drop(
            "INSERT INTO pdns.domainmetadata (domain_id, kind, content) VALUES (?, ?, ?)",
            (id, kind, content),
        )
        .await?;
    }
    for k in saved.keys.iter().cloned() {
        tx.exec_drop(
            "INSERT INTO pdns.cryptokeys (domain_id, flags, active, published, content) VALUES (?, ?, ?, ?, ?)",
            (id, k.flags, k.active, k.published.unwrap_or(1), k.content),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn created_accounts(sql: &str) -> Vec<(String, String, String)> {
    sql.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("CREATE USER IF NOT EXISTS ")?;
            let account = rest.split(" IDENTIFIED").next()?.trim().trim_end_matches(';').trim();
            let (user, host) = account.split_once('@')?;
            let unquote = |s: &str| -> Option<String> {
                let q = s.chars().next()?;
                if !matches!(q, '`' | '\'' | '"') || s.len() < 2 || !s.ends_with(q) {
                    return None;
                }
                let inner = &s[1..s.len() - 1];
                (!inner.contains(['`', '\'', '"', ';', '\\'])).then(|| inner.to_string())
            };
            let user = unquote(user)?;
            let host = unquote(host)?;
            Some((account.to_string(), user, host))
        })
        .collect()
}

fn new_accounts(listed: &[(String, String, String)], here: &[(String, String)]) -> Vec<String> {
    listed
        .iter()
        .filter(|(_, user, _)| !crate::handlers::databases::is_reserved_user(user))
        .filter(|(_, user, host)| !here.iter().any(|(u, h)| u == user && h.eq_ignore_ascii_case(host)))
        .map(|(account, _, _)| account.clone())
        .collect()
}

fn dump_needs_pgvector(contents: &str) -> bool {
    contents.lines().any(|l| l.contains(" EXTENSION - vector"))
}

async fn step_postgres(state: &AppState, m: &Manifest, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let dir = stage.join("db/postgres");
    if !dir.exists() {
        return Ok(());
    }
    let _ = exec::run("systemctl", ["start", "postgresql"]).await;
    let roles = dir.join("roles.sql");
    if roles.exists() {
        let p = roles.to_string_lossy().into_owned();
        exec::run("bash", ["-c", r#"runuser -u postgres -- psql -X -q < "$1""#, "roles", p.as_str()]).await?;
    }
    let dumps: Vec<(String, String)> = m
        .inventory
        .postgres_databases
        .iter()
        .map(|db| (db.clone(), dir.join(format!("{}.dump", super::dumps::file_safe(db)))))
        .filter(|(_, p)| p.exists())
        .map(|(db, p)| (db, p.to_string_lossy().into_owned()))
        .collect();
    let mut vector = false;
    for (_, p) in &dumps {
        vector |= dump_needs_pgvector(&exec::run("pg_restore", ["-l", p.as_str()]).await?.stdout);
    }
    if vector && !crate::handlers::postgres::pgvector_status().await.map(|s| s.0.available).unwrap_or(false) {
        install(state, "pgvector", task).await?;
    }
    for (db, p) in &dumps {
        if j.restored_pg_dbs.contains(db) {
            continue;
        }
        if j.created_pg_dbs.contains(db) {
            exec::run("runuser", ["-u", "postgres", "--", "dropdb", "--if-exists", "--force", db.as_str()]).await?;
        } else {
            let sql = format!("SELECT 1 FROM pg_database WHERE datname = '{}'", db.replace('\'', "''"));
            if crate::transfer::target::pg_has(&sql).await {
                return Err(AgentError::Conflict(format!(
                    "this server has a PostgreSQL database named {db} of its own; rename or remove it, then import again"
                )));
            }
            j.created_pg_dbs.push(db.clone());
            save_journal(j).await?;
        }
        task.log(format!("restoring PostgreSQL {db}"));
        exec::run(
            "bash",
            ["-c", r#"runuser -u postgres -- pg_restore --create --exit-on-error -d postgres < "$1""#, "restore", p.as_str()],
        )
        .await?;
        j.restored_pg_dbs.push(db.clone());
        save_journal(j).await?;
    }
    Ok(())
}

fn stopped_apps(stage: &Path) -> Vec<String> {
    read_json(&stage.join("system/settings.json"))
        .get("stopped_apps")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

async fn step_docker(state: &AppState, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let vol_root = stage.join("fs/var/lib/docker/volumes");
    let docker = read_json(&stage.join("system/docker.json"));
    if has_cmd("docker").await && vol_root.exists() {
        let containers = old_containers(stage);
        let ours: Vec<&str> = CONTAINER_RECIPES.iter().copied().filter(|c| containers.iter().any(|x| x == c)).collect();
        for c in &ours {
            let _ = exec::run("docker", ["stop", c]).await;
        }
        let labels: HashMap<String, Vec<String>> = docker
            .get("volumes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| {
                        let name = v.get("Name")?.as_str()?.to_string();
                        let labels = v
                            .get("Labels")
                            .and_then(Value::as_object)
                            .map(|o| o.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect())
                            .unwrap_or_default();
                        Some((name, labels))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut rd = tokio::fs::read_dir(&vol_root).await?;
        while let Ok(Some(e)) = rd.next_entry().await {
            let name = e.file_name().to_string_lossy().into_owned();
            let data = e.path().join("_data");
            let placed_key = format!("docker-volume:{name}");
            if !data.exists() || j.placed.contains(&placed_key) {
                continue;
            }
            let mut args: Vec<String> = vec!["volume".into(), "create".into()];
            for l in labels.get(&name).cloned().unwrap_or_default() {
                args.push("--label".into());
                args.push(l);
            }
            args.push(name.clone());
            exec::run("docker", args.iter().map(String::as_str)).await?;
            let mount = exec::run("docker", ["volume", "inspect", "-f", "{{.Mountpoint}}", name.as_str()]).await?.stdout;
            let mount = PathBuf::from(mount.trim());
            fill_from_stage(&data, &mount, &placed_key, true, j).await?;
            j.placed.push(placed_key);
            save_journal(j).await?;
            task.log(format!("volume {name} filled"));
        }
        for c in &ours {
            let _ = exec::run("docker", ["start", c]).await;
        }
        if !ours.is_empty() {
            j.notes.push(format!(
                "{} run with their data from the old server; check their settings under Apps > Quick install (host names, URLs)",
                ours.join(", ")
            ));
        }
    }
    let redis = stage.join("fs/var/lib/redis");
    const REDIS_KEY: &str = "redis:/var/lib/redis";
    if redis.exists() && !j.placed.iter().any(|p| p == REDIS_KEY) && has_cmd("redis-server").await {
        let _ = exec::run("systemctl", ["stop", "redis-server"]).await;
        let filled = fill_from_stage(&redis, Path::new("/var/lib/redis"), REDIS_KEY, false, j).await;
        let _ = exec::run("chown", ["-R", "redis:redis", "/var/lib/redis"]).await;
        let _ = exec::run("systemctl", ["start", "redis-server"]).await;
        filled?;
        j.placed.push(REDIS_KEY.to_string());
        save_journal(j).await?;
        task.log("Redis data put back");
    }
    let apps: Vec<(String, String, u16, String)> = state
        .panel_db
        .with(|c| {
            let mut s = c.prepare("SELECT name, source_dir, port, subdomain FROM apps")?;
            let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u16, r.get(3)?)))?;
            rows.collect()
        })
        .unwrap_or_default();
    let stopped = stopped_apps(stage);
    for (name, source_dir, port, subdomain) in apps {
        if !Path::new(&format!("/etc/vps-panel/apps/{name}.docker.json")).exists() {
            continue;
        }
        if stopped.contains(&name) {
            j.notes.push(format!("Docker app {name} was stopped on the old server, so it was not started here; press Deploy on it when you need it"));
            continue;
        }
        task.log(format!("Docker app {name}: getting its image"));
        let req: crate::handlers::apps::CreateApp = match serde_json::from_value(serde_json::json!({
            "name": name, "source_dir": source_dir, "port": port, "subdomain": subdomain,
            "issue_ssl": false, "skip_dns_check": true, "step": "all", "runtime": "docker",
        })) {
            Ok(r) => r,
            Err(e) => {
                j.notes.push(format!("Docker app {name}: {e}"));
                continue;
            }
        };
        let acme = state.config.acme_email.clone();
        if let Err(e) = Box::pin(crate::handlers::docker_apps::run_deploy(&state.config, &acme, &req, task)).await {
            j.notes.push(format!("Docker app {name} did not start ({e}); deploy it again from Apps"));
        }
    }
    Ok(())
}

async fn step_services(state: &AppState, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    let mut quarantined = Vec::new();
    for _ in 0..50 {
        match exec::run("nginx", ["-t"]).await {
            Ok(_) => break,
            Err(AgentError::Subprocess { stderr, .. }) => {
                let bad = stderr
                    .lines()
                    .find_map(|l| l.split(" in /etc/nginx/sites-enabled/").nth(1))
                    .and_then(|rest| rest.split(':').next())
                    .map(str::to_string);
                let Some(bad) = bad.filter(|b| b != "vps-panel.conf") else {
                    j.notes.push(format!("nginx refuses its configuration: {}", stderr.lines().last().unwrap_or("")));
                    break;
                };
                let _ = tokio::fs::remove_file(format!("/etc/nginx/sites-enabled/{bad}")).await;
                quarantined.push(bad);
            }
            Err(e) => return Err(e),
        }
    }
    if !quarantined.is_empty() {
        j.notes.push(format!(
            "nginx refused these sites, which are switched off (their files stay in sites-available): {}",
            quarantined.join(", ")
        ));
    }
    let _ = exec::run("systemctl", ["reload", "nginx"]).await;

    let apps: Vec<String> = state
        .panel_db
        .with(|c| {
            let mut s = c.prepare("SELECT name FROM apps")?;
            let rows = s.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect()
        })
        .unwrap_or_default();
    let stopped = stopped_apps(stage);
    for name in apps {
        if Path::new(&format!("/etc/vps-panel/apps/{name}.docker.json")).exists() {
            continue;
        }
        if stopped.contains(&name) {
            j.notes.push(format!("app {name} was stopped on the old server and is left stopped here"));
            continue;
        }
        let unit = format!("vps-app-{name}");
        match exec::run("systemctl", ["enable", "--now", unit.as_str()]).await {
            Ok(_) => task.log(format!("app {name} started")),
            Err(e) => j.notes.push(format!("app {name} did not start: {e}")),
        }
    }
    if let Err(e) = crate::handlers::ssl::regenerate_mail_sni(state).await {
        j.notes.push(format!("mail certificates map: {e}"));
    }
    for (verb, unit) in [("reload", "postfix"), ("reload", "dovecot"), ("restart", "rspamd"), ("reload", "fail2ban"), ("reload", "pdns")] {
        let _ = exec::run("systemctl", [verb, unit]).await;
    }
    crate::handlers::mail_ip::ensure_at_startup(state.clone()).await;
    Ok(())
}

pub(crate) fn ufw_args(line: &str) -> Option<Vec<String>> {
    let rest = line.trim().strip_prefix("ufw ")?;
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in rest.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    (!args.is_empty()).then_some(args)
}

fn other_rules(added: &str) -> Vec<&str> {
    added.lines().map(str::trim).filter(|l| l.starts_with("ufw ") && !l.starts_with("ufw allow")).collect()
}

async fn step_settings(state: &AppState, stage: &Path, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let fw = read_json(&stage.join("system/firewall.json"));
    let ours = exec::run("ufw", ["show", "added"]).await.map(|o| o.stdout).unwrap_or_default();
    let mut added = 0;
    let rules = fw.get("ufw_added").and_then(Value::as_str).unwrap_or("");
    let left_out: Vec<&str> = other_rules(rules).into_iter().filter(|r| !ours.lines().any(|l| l.trim() == *r)).collect();
    if !left_out.is_empty() {
        j.notes.push(format!(
            "these firewall rules of the old server were not taken over; add the ones you still need: {}",
            left_out.join("; ")
        ));
    }
    for line in rules.lines() {
        let line = line.trim();
        if !line.starts_with("ufw allow") || ours.lines().any(|l| l.trim() == line) {
            continue;
        }
        if let Some(args) = ufw_args(line) {
            if exec::run("ufw", args.iter().map(String::as_str)).await.is_ok() {
                added += 1;
            }
        }
    }
    if added > 0 {
        task.log(format!("firewall: {added} allow rule(s) of the old server added"));
    }

    if let Ok(text) = tokio::fs::read_to_string(stage.join("fs/etc/ssh/sshd_config.d/00-vps-panel.conf")).await {
        let mut port = None;
        let mut idle = None;
        let mut password = None;
        let mut root = None;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(k), Some(v)) = (parts.next(), parts.next()) else { continue };
            match k.to_ascii_lowercase().as_str() {
                "port" => port = v.parse::<u16>().ok(),
                "channeltimeout" => {
                    idle = v.strip_prefix("session=").and_then(|m| m.strip_suffix('m')).and_then(|m| m.parse::<u32>().ok())
                }
                "passwordauthentication" => password = Some(v == "yes"),
                "permitrootlogin" => root = Some(v.to_string()),
                _ => {}
            }
        }
        if port.is_some() || idle.is_some() || password.is_some() || root.is_some() {
            let req = crate::handlers::ssh::SshServerConfigUpdate {
                port,
                idle_timeout_minutes: idle,
                password_auth: password,
                permit_root_login: root,
                force: false,
            };
            match crate::handlers::ssh::config_set(Json(req)).await {
                Ok(_) => task.log("SSH server settings of the old server applied"),
                Err(e) => j.notes.push(format!("SSH server settings were not applied ({e}); set them under Settings > SSH server")),
            }
        }
    }

    let settings = read_json(&stage.join("system/settings.json"));
    let swap_here = tokio::fs::read_to_string("/proc/swaps").await.unwrap_or_default().lines().count() > 1;
    let swap_kib: u64 = settings
        .get("swaps")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .and_then(|l| l.split_whitespace().nth(2))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if !swap_here && swap_kib > 0 {
        let req = crate::handlers::swap::SetSwapReq {
            size_mb: swap_kib / 1024,
            swappiness: settings.get("swappiness").and_then(Value::as_u64).unwrap_or(60) as u32,
        };
        match crate::handlers::swap::set(State(state.clone()), Json(req)).await {
            Ok(a) => wait_task(state, &a.0.task_id).await,
            Err(e) => j.notes.push(format!("swap was not made ({e})")),
        }
    }
    let named_keys = merge::has_mcp_keys(&stage.join("panel/panel.db"));
    if let Some(token) = settings.pointer("/env/MCP_TOKEN").and_then(Value::as_str).filter(|_| !named_keys) {
        if let Err(e) = set_env_key(state, "MCP_TOKEN", token).await {
            j.notes.push(format!("MCP_TOKEN was not set ({e})"));
        }
    }
    j.notes.push("Settings > Panel access is this server's own: enter the old server's allowed addresses again if you used them".into());
    j.notes.push("Automatic backups and the copy outside the server are this server's own: turn them on under Backups if you used them".into());
    Ok(())
}

async fn wait_task(state: &AppState, id: &str) {
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match state.tasks.get(id) {
            Some(t) if t.status.as_str() == "succeeded" || t.status.as_str() == "failed" => return,
            None => return,
            _ => {}
        }
    }
}

async fn set_env_key(state: &AppState, key: &str, value: &str) -> AgentResult<()> {
    if value.contains('\n') {
        return Err(AgentError::Invalid("value with a newline".into()));
    }
    let path = Path::new("/etc/vps-panel/.env");
    let text = tokio::fs::read_to_string(path).await?;
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            if l.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
                found = true;
                format!("{key}={value}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        out.push(format!("{key}={value}"));
    }
    let mut body = out.join("\n");
    body.push('\n');
    crate::fs_atomic::write(path, body.as_bytes(), 0o640).await?;
    crate::fs_atomic::chown_blocking(path, 0, state.config.vps_panel_gid)?;
    Ok(())
}

async fn step_panel_b(state: &AppState, stage: &Path, replaces_old: bool, task: &TaskHandle) -> AgentResult<()> {
    let db = stage.join("panel/panel.db");
    let keys = state.panel_db.with(|c| merge::merge_panel_part_b(c, &db, replaces_old))?;
    if keys > 0 {
        task.log(format!("{keys} MCP key(s) of the old server work here too, with the same access"));
    }
    if replaces_old {
        let key = stage.join("panel/node-identity.key");
        if key.exists() {
            let dest = state.config.panel_db_path.with_file_name("node-identity.key");
            tokio::fs::copy(&key, &dest).await?;
            crate::fs_atomic::chmod(&dest, 0o600).await?;
            if let Some(uid) = state.config.vps_panel_uid {
                crate::fs_atomic::chown_blocking(&dest, uid, state.config.vps_panel_gid)?;
            }
            task.log("My Networks: this server takes the old server's place (shut the old one down)");
        }
    }
    task.log("panel users, settings and history taken over; everyone signs in again");
    Ok(())
}

#[derive(Deserialize)]
pub struct DiscardReq {
    pub name: String,
}

pub async fn discard(State(state): State<AppState>, Json(req): Json<DiscardReq>) -> AgentResult<Json<crate::ipc::OkResponse>> {
    if state.tasks.any_live_with_prefix(DISCARD_KIND) {
        return Err(AgentError::Conflict(DISCARD_GOES_ON.into()));
    }
    if state.tasks.any_live_with_prefix("snapshots.") {
        return Err(AgentError::Conflict("a snapshot task is running".into()));
    }
    if !format::is_valid_stem(&req.name) {
        return Err(AgentError::Invalid("not a snapshot name".into()));
    }
    let Some(j) = load_journal(&req.name).await else {
        let _ = tokio::fs::remove_dir_all(staging(&req.name)).await;
        return Ok(Json(crate::ipc::OkResponse::default()));
    };
    if j.finished {
        return Err(AgentError::Conflict("that import finished; there is nothing to discard".into()));
    }
    let task = state.tasks.create_alone(DISCARD_KIND, &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let work = tokio::spawn(async move {
        task.start();
        let result = Box::pin(run_discard(&state, &req.name, j)).await;
        match &result {
            Ok(()) => task.log("what the import put here is removed, and this server's own files are back"),
            Err(e) => task.log(e.to_string()),
        }
        task.finish(result.is_ok());
        result
    });
    finished_soon(work, DISCARD_GOES_ON).await?;
    Ok(Json(crate::ipc::OkResponse::default()))
}

const DISCARD_KIND: &str = "snapshots.discard";
const DISCARD_GOES_ON: &str = "Discard is still working in the background. It is done when its line on the Tasks page says so.";

pub(crate) async fn finished_soon(work: tokio::task::JoinHandle<AgentResult<()>>, goes_on: &str) -> AgentResult<()> {
    match tokio::time::timeout(Duration::from_secs(50), work).await {
        Ok(done) => done.map_err(|e| AgentError::Other(anyhow::anyhow!("discard: {e}")))?,
        Err(_) => Err(AgentError::Conflict(goes_on.into())),
    }
}

async fn run_discard(state: &AppState, stem: &str, mut j: Journal) -> AgentResult<()> {
    let stage = staging(stem);
    j.discarding = true;
    let _ = save_journal(&j).await;
    let mut not_back: Vec<String> = Vec::new();
    for p in &j.placed {
        if let Some(unit) = p.strip_prefix("/etc/systemd/system/") {
            if !unit.contains('/') && (unit.ends_with(".service") || unit.ends_with(".timer")) {
                let _ = exec::run("systemctl", ["disable", "--now", unit]).await;
            }
        }
    }
    match state.mariadb.pool().get_conn().await {
        Ok(mut conn) => {
            for db in std::mem::take(&mut j.created_dbs) {
                if crate::handlers::databases::is_reserved_db(&db) {
                    continue;
                }
                if conn.query_drop(format!("DROP DATABASE IF EXISTS `{}`", db.replace('`', "``"))).await.is_err() {
                    j.created_dbs.push(db);
                }
            }
            if let Some(accounts) = j.new_db_accounts.take() {
                let mut left = Vec::new();
                for account in accounts {
                    if conn.query_drop(format!("DROP USER IF EXISTS {account}")).await.is_err() {
                        left.push(account);
                    }
                }
                j.new_db_accounts = if left.is_empty() { None } else { Some(left) };
            }
            let ids = std::mem::take(&mut j.zone_ids);
            let names = std::mem::take(&mut j.zones);
            for (at, id) in ids.into_iter().enumerate() {
                if delete_zone(&mut conn, id).await.is_err() {
                    j.zone_ids.push(id);
                    j.zones.push(names.get(at).cloned().unwrap_or_default());
                }
            }
            for id in std::mem::take(&mut j.mail_domain_ids) {
                if conn.exec_drop("DELETE FROM mail.virtual_domains WHERE id = ?", (id,)).await.is_err() {
                    j.mail_domain_ids.push(id);
                }
            }
            if let Some(what) = not_removed(&j) {
                not_back.push(format!("what the import added could not all be removed ({what})"));
            }
            if let Some(saved) = j.own_zone.clone() {
                match restore_zone(&mut conn, &saved).await {
                    Ok(()) => {
                        if let Err(e) = exec::run("pdnsutil", ["rectify-zone", saved.name.as_str()]).await {
                            tracing::warn!(zone = %saved.name, error = %e, "discard: could not rectify the zone");
                        }
                        j.own_zone = None;
                    }
                    Err(e) => {
                        tracing::warn!(zone = %saved.name, error = %e, "discard: could not put the zone back");
                        not_back.push(format!("this server's own DNS zone {} is not back ({e})", saved.name));
                    }
                }
            }
            let _ = save_journal(&j).await;
        }
        Err(e) => {
            if mariadb_left(&j) {
                not_back.push(format!(
                    "MariaDB could not be reached ({e}), so the imported databases, accounts, DNS zones and mail domains are still there{}",
                    if j.own_zone.is_some() { " and this server's own DNS zone is not back" } else { "" }
                ));
            }
        }
    }
    let _ = exec::run("pdns_control", ["rediscover"]).await;
    let _ = exec::run("pdns_control", ["purge"]).await;
    let before = stage.join("panel-before.db");
    if before.exists() {
        match state.panel_db.with(|c| merge::restore_panel_part_a(c, &before)) {
            Ok(()) => {
                let _ = tokio::fs::remove_file(&before).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "discard: could not put the panel records back");
                not_back.push(format!("the panel's own apps, sites and domains are not back ({e})"));
            }
        }
    }
    for db in &j.created_pg_dbs {
        if !crate::handlers::postgres::is_reserved_db(db) {
            let _ = exec::run("runuser", ["-u", "postgres", "--", "dropdb", "--if-exists", db.as_str()]).await;
        }
    }
    j.created_pg_dbs.clear();
    for u in &j.created_users {
        let _ = exec::run("userdel", [u.as_str()]).await;
    }
    j.created_users.clear();
    let mut not_removed_paths = Vec::new();
    for p in std::mem::take(&mut j.placed).into_iter().rev() {
        if let Some(vol) = p.strip_prefix("docker-volume:") {
            if exec::run("docker", ["volume", "rm", "-f", vol]).await.is_err() {
                tracing::warn!(volume = %vol, "discard: Docker volume left in place (a container uses it)");
            }
            continue;
        }
        let path = Path::new(&p);
        if let Err(e) = remove_unfinished_move(path) {
            tracing::warn!(path = %p, error = %e, "discard: a half copied file was left in place");
        }
        if j.replaced.contains(&p) {
            continue;
        }
        if path.components().count() < 3 {
            continue;
        }
        let removed = if path.is_dir() && !path.is_symlink() {
            tokio::fs::remove_dir_all(path).await
        } else {
            tokio::fs::remove_file(path).await
        };
        if removed.is_err() && tokio::fs::symlink_metadata(path).await.is_ok() {
            not_removed_paths.push(p);
        }
    }
    not_removed_paths.reverse();
    if !not_removed_paths.is_empty() {
        not_back.push(format!(
            "{} file(s) the import put in place could not be removed: {}",
            not_removed_paths.len(),
            not_removed_paths.join(", ")
        ));
    }
    j.placed = not_removed_paths;
    let _ = save_journal(&j).await;
    let mut left = Vec::new();
    for p in std::mem::take(&mut j.replaced) {
        let kept = stage.join("replaced").join(p.trim_start_matches('/'));
        let path = PathBuf::from(&p);
        if tokio::fs::symlink_metadata(&kept).await.is_err() {
            continue;
        }
        if !matches!(tokio::task::spawn_blocking(move || put_back(&kept, &path)).await, Ok(Ok(()))) {
            left.push(p);
        }
    }
    if !left.is_empty() {
        not_back.push(format!("{} file(s) this server had are not back: {}", left.len(), left.join(", ")));
    }
    j.replaced = left;
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    if crate::handlers::nginx::test_config().await.is_ok() {
        let _ = exec::run("systemctl", ["reload", "nginx"]).await;
    }
    if !not_back.is_empty() {
        let _ = save_journal(&j).await;
        return Err(AgentError::Other(anyhow::anyhow!(
            "Discard did not finish: {}. The staging with the saved copies is kept: run Discard again once that is fixed.",
            not_back.join("; ")
        )));
    }
    let _ = tokio::fs::remove_dir_all(&stage).await;
    Ok(())
}

async fn delete_zone(conn: &mut mysql_async::Conn, id: i64) -> AgentResult<()> {
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    for t in ["records", "domainmetadata", "cryptokeys", "comments"] {
        tx.exec_drop(format!("DELETE FROM pdns.{t} WHERE domain_id = ?"), (id,)).await?;
    }
    tx.exec_drop("DELETE FROM pdns.domains WHERE id = ?", (id,)).await?;
    tx.commit().await?;
    Ok(())
}

fn not_removed(j: &Journal) -> Option<String> {
    let mut parts = Vec::new();
    if !j.created_dbs.is_empty() {
        parts.push(format!("databases {}", j.created_dbs.join(", ")));
    }
    if let Some(accounts) = j.new_db_accounts.as_ref().filter(|a| !a.is_empty()) {
        parts.push(format!("MariaDB accounts {}", accounts.join(", ")));
    }
    if !j.zone_ids.is_empty() {
        let names: Vec<&str> = j.zones.iter().map(String::as_str).filter(|z| !z.is_empty()).collect();
        parts.push(if names.is_empty() {
            format!("{} DNS zone(s)", j.zone_ids.len())
        } else {
            format!("DNS zones {}", names.join(", "))
        });
    }
    if !j.mail_domain_ids.is_empty() {
        parts.push(format!("{} mail domain(s)", j.mail_domain_ids.len()));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

fn put_back(kept: &Path, path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => std::fs::remove_dir_all(path)?,
        Ok(_) => std::fs::remove_file(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    move_path(kept, path)
}

fn mariadb_left(j: &Journal) -> bool {
    !j.created_dbs.is_empty()
        || j.new_db_accounts.as_ref().is_some_and(|a| !a.is_empty())
        || !j.zone_ids.is_empty()
        || !j.mail_domain_ids.is_empty()
        || j.own_zone.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_service_with_a_refused_start_command_is_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        let units = tmp.path().join("etc/systemd/system");
        std::fs::create_dir_all(&units).unwrap();
        for (file, start) in [
            ("vps-app-shop.service", "/usr/bin/npm start"),
            ("vps-app-old.service", "-/usr/bin/npm start"),
            ("mariadb.service", "-/usr/sbin/mariadbd"),
        ] {
            std::fs::write(units.join(file), format!("[Service]\nExecStartPre=-/usr/bin/true\nExecStart={start}\n")).unwrap();
        }
        assert_eq!(leave_out_refused_units(tmp.path()), ["old"]);
        assert!(units.join("vps-app-shop.service").exists() && units.join("mariadb.service").exists());
        assert!(!units.join("vps-app-old.service").exists());
        assert!(leave_out_refused_units(&tmp.path().join("none")).is_empty());
    }

    #[test]
    fn placement_keeps_this_servers_own_configuration() {
        for p in [
            "/etc/postfix/main.cf",
            "/etc/ssh/sshd_config.d/00-vps-panel.conf",
            "/etc/nginx/sites-enabled/vps-panel.conf",
            "/root/.ssh/authorized_keys",
            "/etc/fail2ban/jail.d/zz-vps-panel.conf",
            "/var/lib/docker/volumes/x/_data",
            "/etc/vps-panel/certs/panel.example.net",
        ] {
            assert!(matches!(placement(p, "panel.example.net"), Place::Skip), "{p}");
        }
        for p in [
            "/srv/apps/shop",
            "/etc/nginx/sites-available/site-shop.example.com",
            "/etc/systemd/system/vps-app-shop.service",
            "/etc/vps-panel/certs/shop.example.com",
            "/etc/fail2ban/jail.d/zzz-vps-panel-policy.conf",
            "/var/vmail/example.com",
            "/var/lib/rspamd/dkim/example.com.default.key",
        ] {
            assert!(matches!(placement(p, "panel.example.net"), Place::Put), "{p}");
        }
    }

    #[test]
    fn ufw_rule_lines() {
        assert_eq!(ufw_args("ufw allow 8080/tcp").unwrap(), vec!["allow", "8080/tcp"]);
        assert_eq!(
            ufw_args("ufw allow 5432/tcp comment 'Postgres for the app'").unwrap(),
            vec!["allow", "5432/tcp", "comment", "Postgres for the app"]
        );
        assert_eq!(ufw_args("something else"), None);
    }

    #[test]
    fn ssh_host_blocks() {
        let cfg = "# top\nHost github-shop\n  HostName github.com\n  IdentityFile ~/.ssh/github_shop\nHost other\n  User x\n";
        let b = host_blocks(cfg);
        assert_eq!(b.len(), 2);
        assert!(b[0].starts_with("Host github-shop\n") && b[0].contains("IdentityFile"));
    }

    #[test]
    fn files_are_placed_merged_and_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from/srv");
        let to = tmp.path().join("to/srv");
        std::fs::create_dir_all(from.join("apps/shop")).unwrap();
        std::fs::write(from.join("apps/shop/app.js"), b"new").unwrap();
        std::fs::create_dir_all(to.join("apps/shop")).unwrap();
        std::fs::write(to.join("apps/shop/app.js"), b"old").unwrap();
        std::fs::write(to.join("apps/keep.txt"), b"here").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o770)).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut placed = Vec::new();
        let mut replaced = Vec::new();
        place_tree(&from, &to, "", None, &mut |m| Ok(note_move(m, &mut placed, &mut replaced))).unwrap();
        assert_eq!(std::fs::read(to.join("apps/shop/app.js")).unwrap(), b"new");
        assert_eq!(std::fs::read(to.join("apps/keep.txt")).unwrap(), b"here");
        assert_eq!(placed, vec![to.join("apps/shop/app.js").to_string_lossy().into_owned()]);
        assert_eq!(
            std::fs::metadata(&to).unwrap().mode() & 0o777,
            0o755,
            "a folder that is here already keeps its mode"
        );
    }

    #[test]
    fn a_staged_folder_replaces_the_live_one_and_a_resume_keeps_what_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join("stage/var/lib/redis");
        let live = tmp.path().join("live/redis");
        std::fs::create_dir_all(staged.join("appendonlydir")).unwrap();
        std::fs::write(staged.join("dump.rdb"), b"old server").unwrap();
        std::fs::write(staged.join("appendonlydir/a.aof"), b"aof").unwrap();
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("dump.rdb"), b"fresh install").unwrap();
        std::fs::write(live.join("stray"), b"x").unwrap();
        empty_dir(&live);
        assert_eq!(move_children(&staged, &live, false).unwrap(), 2);
        assert_eq!(std::fs::read(live.join("dump.rdb")).unwrap(), b"old server");
        assert_eq!(std::fs::read(live.join("appendonlydir/a.aof")).unwrap(), b"aof");
        assert!(!live.join("stray").exists());
        assert!(!staged.exists(), "nothing left staged for a resume to move again");

        let staged = tmp.path().join("stage2/vol/_data");
        let live = tmp.path().join("live2/vol");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("moved.db"), b"moved before the stop").unwrap();
        std::fs::write(live.join("half.db"), b"ha").unwrap();
        std::fs::write(staged.join("half.db"), b"half, whole").unwrap();
        assert_eq!(move_children(&staged, &live, false).unwrap(), 1);
        assert_eq!(std::fs::read(live.join("moved.db")).unwrap(), b"moved before the stop");
        assert_eq!(std::fs::read(live.join("half.db")).unwrap(), b"half, whole");
    }

    #[test]
    fn a_move_to_another_disk_is_whole_or_not_there() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("stage/shop");
        let to = tmp.path().join("srv/shop");
        std::fs::create_dir_all(from.join("uploads")).unwrap();
        std::fs::write(from.join("uploads/a.txt"), b"a").unwrap();
        std::fs::create_dir_all(tmp.path().join("srv/.vps-panel-moving-shop/uploads")).unwrap();
        std::fs::write(tmp.path().join("srv/.vps-panel-moving-shop/uploads/half"), b"h").unwrap();
        copy_then_rename(&from, &to).unwrap();
        assert_eq!(std::fs::read(to.join("uploads/a.txt")).unwrap(), b"a");
        assert!(!to.join("uploads/half").exists() && !from.exists());
        assert_eq!(std::fs::read_dir(tmp.path().join("srv")).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(tmp.path().join("stage")).unwrap().count(), 0);
        assert!(copy_then_rename(&from, &tmp.path().join("srv/none")).is_err());
        assert_eq!(std::fs::read_dir(tmp.path().join("srv")).unwrap().count(), 1);
    }

    #[test]
    fn leftovers_of_a_finished_move_are_not_moved_again() {
        let tmp = tempfile::tempdir().unwrap();
        let (staged, live) = (tmp.path().join("stage/_data"), tmp.path().join("live"));
        std::fs::create_dir_all(staged.join(".vps-panel-moved-db")).unwrap();
        std::fs::write(staged.join("new"), b"n").unwrap();
        assert_eq!(move_children(&staged, &live, false).unwrap(), 1);
        assert!(!live.join(".vps-panel-moved-db").exists() && !staged.exists());
    }

    #[test]
    fn placing_goes_on_after_a_stop_without_losing_this_servers_files() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("stage/fs/etc/cron.d");
        let to = tmp.path().join("live/etc/cron.d");
        let aside = tmp.path().join("stage/replaced");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        for name in ["one", "two"] {
            std::fs::write(from.join(name), b"old server").unwrap();
        }
        std::fs::write(to.join("one"), b"this server").unwrap();
        let (mut placed, mut replaced) = (Vec::new(), Vec::new());
        let mut left = 1;
        let stopped = place_tree(&from.join("one"), &to.join("one"), "", Some(&aside), &mut |m| {
            let seen = note_move(m, &mut placed, &mut replaced);
            if seen == Before::New {
                if left == 0 {
                    return Err(std::io::Error::other("stopped"));
                }
                left -= 1;
            }
            Ok(seen)
        });
        assert!(stopped.is_err());
        let kept = |name: &str| aside.join(to.join(name).to_string_lossy().trim_start_matches('/'));
        assert_eq!(std::fs::read(kept("one")).unwrap(), b"this server");
        assert_eq!(replaced.len(), 1);
        placed.clear();

        place_tree(&from, &to, "", Some(&aside), &mut |m| Ok(note_move(m, &mut placed, &mut replaced))).unwrap();
        assert_eq!(std::fs::read(to.join("one")).unwrap(), b"old server");
        assert_eq!(std::fs::read(to.join("two")).unwrap(), b"old server");
        assert_eq!((placed.len(), replaced.len()), (2, 1));

        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("one"), b"old server").unwrap();
        place_tree(&from, &to, "", Some(&aside), &mut |m| Ok(note_move(m, &mut placed, &mut replaced))).unwrap();
        assert!(!from.join("one").exists());
        assert_eq!(std::fs::read(kept("one")).unwrap(), b"this server");
    }

    #[test]
    fn owners_are_changed_once_however_often_the_step_runs() {
        let ids = HashMap::from([(1001, 1002), (1002, 1001), (1005, 0)]);
        let again = |id: u32| mark_owner(id, &ids).unwrap_or(id);
        for (old, new) in [(1001, 1002), (1002, 1001), (1005, 0), (33, 33)] {
            let marked = again(again(old));
            let done = unmark_owner(marked).unwrap_or(marked);
            assert_eq!(done, new);
            assert_eq!(unmark_owner(done), None);
        }
    }

    #[test]
    fn firewall_rules_that_are_not_taken_over_are_named() {
        let rules = "Added user rules (see 'ufw status' for running firewall):\nufw allow 80/tcp\nufw deny from 203.0.113.9\nufw limit 22/tcp\nufw reject 25\n";
        assert_eq!(other_rules(rules), ["ufw deny from 203.0.113.9", "ufw limit 22/tcp", "ufw reject 25"]);
        assert!(other_rules("ufw allow 80/tcp\n").is_empty());
    }

    #[test]
    fn a_dump_that_needs_pgvector_is_recognised() {
        let toc = ";\n; Archive created at 2026-01-02\n2; 3079 16385 EXTENSION - vector \n3; 0 0 COMMENT - EXTENSION vector \n";
        assert!(dump_needs_pgvector(toc));
        assert!(!dump_needs_pgvector("2; 3079 16385 EXTENSION - pgcrypto \n5; 0 0 TABLE public vector shop\n"));
    }

    #[test]
    fn a_replaced_file_is_kept_aside_for_discard() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("stage/fs/etc/cron.d");
        let to = tmp.path().join("live/etc/cron.d");
        let aside = tmp.path().join("stage/replaced");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("vps-panel-backup"), b"old server").unwrap();
        std::fs::write(to.join("vps-panel-backup"), b"fresh install").unwrap();
        let (mut placed, mut replaced) = (Vec::new(), Vec::new());
        place_tree(&from, &to, "", Some(&aside), &mut |m| Ok(note_move(m, &mut placed, &mut replaced))).unwrap();
        let target = to.join("vps-panel-backup");
        assert_eq!(std::fs::read(&target).unwrap(), b"old server");
        assert_eq!(replaced, vec![target.to_string_lossy().into_owned()]);
        let kept = aside.join(target.to_string_lossy().trim_start_matches('/'));
        assert_eq!(std::fs::read(kept).unwrap(), b"fresh install");
    }

    #[test]
    fn discard_drops_only_the_accounts_users_sql_made() {
        let sql = "CREATE USER IF NOT EXISTS `shop`@`localhost` IDENTIFIED BY PASSWORD '*AB';\n\
                   GRANT ALL PRIVILEGES ON `shop`.* TO `shop`@`localhost`;\n\
                   CREATE USER IF NOT EXISTS 'blog'@'%';\n\
                   CREATE USER IF NOT EXISTS `x`@`h`; DROP DATABASE mysql;\n";
        let got = created_accounts(sql);
        assert_eq!(
            got,
            vec![
                ("`shop`@`localhost`".to_string(), "shop".to_string(), "localhost".to_string()),
                ("'blog'@'%'".to_string(), "blog".to_string(), "%".to_string()),
            ]
        );
    }

    #[test]
    fn discard_never_drops_an_account_this_server_had() {
        let sql = "CREATE USER IF NOT EXISTS `shop`@`localhost` IDENTIFIED BY PASSWORD '*AB';\n\
                   CREATE USER IF NOT EXISTS `app`@`localhost`;\n\
                   CREATE USER IF NOT EXISTS `app`@`%`;\n\
                   CREATE USER IF NOT EXISTS `root`@`localhost`;\n\
                   CREATE USER IF NOT EXISTS `blog`@`LocalHost`;\n";
        let here = vec![
            ("app".to_string(), "localhost".to_string()),
            ("root".to_string(), "localhost".to_string()),
            ("blog".to_string(), "localhost".to_string()),
        ];
        assert_eq!(new_accounts(&created_accounts(sql), &here), vec!["`shop`@`localhost`", "`app`@`%`"]);
        assert!(new_accounts(&created_accounts(sql), &[]).iter().all(|a| !a.contains("root")));
    }

    fn own_zone_saved(id: i64) -> SavedZone {
        let rec = |name: &str, kind: &str, content: &str| ZoneRecord {
            name: Some(name.into()),
            kind: Some(kind.into()),
            content: Some(content.into()),
            ttl: Some(3600),
            auth: Some(1),
            ..Default::default()
        };
        SavedZone {
            id,
            name: "example.com".into(),
            kind: "NATIVE".into(),
            host: "panel.example.com".into(),
            records: vec![
                rec("panel.example.com", "A", "203.0.113.10"),
                rec("PANEL.example.com", "AAAA", "2001:db8::10"),
                rec("panel.example.com", "TXT", "\"x\""),
                rec("www.example.com", "A", "203.0.113.20"),
            ],
            meta: vec![(Some("SOA-EDIT-API".into()), Some("DEFAULT".into()))],
            keys: vec![ZoneKey { flags: 257, active: Some(1), published: Some(1), content: Some("Private-key-format: v1.2".into()) }],
        }
    }

    #[test]
    fn only_the_panel_hostnames_addresses_are_kept() {
        let saved = own_zone_saved(7);
        let got: Vec<&str> = own_host_records(&saved).iter().filter_map(|r| r.content.as_deref()).collect();
        assert_eq!(got, vec!["203.0.113.10", "2001:db8::10"]);
    }

    #[test]
    fn a_resume_never_takes_the_snapshots_copy_for_this_servers_zone() {
        let saved = own_zone_saved(7);
        assert!(is_servers_own_zone(7, &saved, &[]));
        assert!(!is_servers_own_zone(42, &saved, &[]));
        assert!(!is_servers_own_zone(42, &saved, &[42]));
        let old = SavedZone { id: 0, ..saved };
        assert!(is_servers_own_zone(7, &old, &[42]));
        assert!(!is_servers_own_zone(42, &old, &[42]));
    }

    #[test]
    fn a_zone_taken_again_gets_its_new_id() {
        let mut j = Journal::default();
        record_zone(&mut j, 41, "example.com");
        record_zone(&mut j, 50, "example.net");
        record_zone(&mut j, 42, "Example.com");
        assert_eq!(j.zone_ids, vec![42, 50]);
        assert_eq!(j.zones, vec!["example.com".to_string(), "example.net".to_string()]);
    }

    #[test]
    fn the_saved_zone_keeps_its_keys_and_an_older_journal_still_loads() {
        let j = Journal { own_zone: Some(own_zone_saved(7)), ..Default::default() };
        let back: Journal = serde_json::from_slice(&serde_json::to_vec(&j).unwrap()).unwrap();
        let z = back.own_zone.unwrap();
        assert_eq!((z.id, z.keys.len(), z.keys[0].flags), (7, 1, 257));
        assert_eq!(z.records[0].auth, Some(1));

        let old = r#"{"snapshot":"s","done":["unpack"],"own_zone":{"name":"example.com","kind":"NATIVE","host":"panel.example.com","records":[],"meta":[]}}"#;
        let j: Journal = serde_json::from_str(old).unwrap();
        let z = j.own_zone.unwrap();
        assert_eq!((z.id, z.keys.len()), (0, 0));
        assert!(j.new_db_accounts.is_none() && !j.own_host_kept && !j.discarding);
    }

    #[test]
    fn discard_knows_when_mariadb_still_has_work() {
        let mut j = Journal::default();
        assert!(!mariadb_left(&j));
        j.new_db_accounts = Some(Vec::new());
        assert!(!mariadb_left(&j));
        j.own_zone = Some(own_zone_saved(7));
        assert!(mariadb_left(&j));
        j.own_zone = None;
        j.zone_ids.push(3);
        assert!(mariadb_left(&j));
    }

    #[test]
    fn discard_puts_the_original_back_over_the_snapshots_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let aside = tmp.path().join("stage/replaced");
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let live = tmp.path().join("live");
        std::fs::create_dir_all(&live).unwrap();
        let srv = live.join("srv");
        std::os::unix::fs::symlink(&data, &srv).unwrap();
        let from = tmp.path().join("stage/fs/srv");
        std::fs::create_dir_all(from.join("apps")).unwrap();
        std::fs::write(from.join("apps/app.js"), b"old server").unwrap();
        let (mut placed, mut replaced) = (Vec::new(), Vec::new());
        place_tree(&from, &srv, "", Some(&aside), &mut |m| Ok(note_move(m, &mut placed, &mut replaced))).unwrap();
        let rel = srv.to_string_lossy().into_owned();
        assert_eq!(placed, vec![rel.clone()]);
        assert_eq!(replaced, vec![rel.clone()]);
        assert!(!std::fs::symlink_metadata(&srv).unwrap().file_type().is_symlink());

        let kept = aside.join(rel.trim_start_matches('/'));
        put_back(&kept, &srv).unwrap();
        assert_eq!(std::fs::read_link(&srv).unwrap(), data, "the link is back");
        assert!(std::fs::symlink_metadata(&kept).is_err());

        let kept = aside.join("etc/cron.d/job");
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, b"fresh install").unwrap();
        let job = live.join("etc/cron.d/job");
        put_back(&kept, &job).unwrap();
        assert_eq!(std::fs::read(&job).unwrap(), b"fresh install");
    }

    #[test]
    fn discard_names_what_it_could_not_remove() {
        let mut j = Journal::default();
        assert_eq!(not_removed(&j), None);
        j.new_db_accounts = Some(Vec::new());
        assert_eq!(not_removed(&j), None);
        j.created_dbs.push("shop".into());
        j.new_db_accounts = Some(vec!["`shop`@`localhost`".into()]);
        record_zone(&mut j, 42, "example.com");
        j.mail_domain_ids.push(5);
        assert_eq!(
            not_removed(&j).as_deref(),
            Some("databases shop; MariaDB accounts `shop`@`localhost`; DNS zones example.com; 1 mail domain(s)")
        );
        j.zones.clear();
        assert!(not_removed(&j).unwrap().contains("1 DNS zone(s)"));
    }

    #[test]
    fn redis_is_left_out_of_the_files_step() {
        assert!(matches!(placement("/var/lib/redis", ""), Place::Skip));
        assert!(matches!(placement("/var/lib/redis/dump.rdb", ""), Place::Skip));
    }

    #[test]
    fn parent_folders_without_an_entry_become_0755() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let fs_root = tmp.path().join("fs");
        for d in ["etc/nginx/sites-available", "var/lib/rspamd/dkim", "etc/systemd/system"] {
            std::fs::create_dir_all(fs_root.join(d)).unwrap();
        }
        for d in ["etc", "etc/nginx", "etc/systemd", "var", "var/lib", "var/lib/rspamd", "var/lib/rspamd/dkim"] {
            std::fs::set_permissions(fs_root.join(d), std::fs::Permissions::from_mode(0o770)).unwrap();
        }
        let roots = vec!["/etc/nginx".to_string(), "/var/lib/rspamd/dkim".to_string(), "/etc/systemd/system".to_string()];
        normalize_implicit_dirs(&fs_root, &roots);
        let mode = |d: &str| std::fs::metadata(fs_root.join(d)).unwrap().mode() & 0o777;
        for implicit in ["etc", "etc/systemd", "var", "var/lib", "var/lib/rspamd"] {
            assert_eq!(mode(implicit), 0o755, "{implicit}");
        }
        assert_eq!(mode("etc/nginx"), 0o770);
        assert_eq!(mode("var/lib/rspamd/dkim"), 0o770);
    }
}
