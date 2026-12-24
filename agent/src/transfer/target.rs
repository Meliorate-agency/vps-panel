use super::*;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::tasks::TaskHandle;
use crate::ipc::{OkResponse, TaskAccepted};
use crate::snapshot::archive;
use crate::snapshot::format::{self as sformat, Index};
use crate::snapshot::pull::{Dest, PullReq};
use crate::state::AppState;
use askama::Template;
use axum::extract::{Path as AxPath, State};
use axum::Json;
use mysql_async::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

pub const PULL_DEST: Dest = Dest {
    link_prefix: LINK_PREFIX,
    dir: IN_DIR,
    what: "transfer",
    kind: KIND,
    valid_name: is_valid_bundle_name,
    file_name: bundle_file,
    done_note: "installing it next",
};

#[derive(Serialize, Clone, Debug, Default)]
pub struct ItemCheck {
    pub kind: String,
    pub name: String,
    pub level: String,
    pub message: String,
    pub new_port: Option<u16>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct CheckResult {
    pub general: Vec<ItemCheck>,
    pub items: Vec<ItemCheck>,
    pub can_accept: bool,
    pub free_bytes: Option<u64>,
}

fn ck(kind: &str, name: &str, level: &str, message: impl Into<String>) -> ItemCheck {
    ItemCheck { kind: kind.into(), name: name.into(), level: level.into(), message: message.into(), new_port: None }
}

async fn exists(p: impl AsRef<Path>) -> bool {
    tokio::fs::symlink_metadata(p.as_ref()).await.is_ok()
}

async fn non_empty_dir(p: &Path) -> bool {
    match tokio::fs::symlink_metadata(p).await {
        Ok(m) if m.is_dir() => match tokio::fs::read_dir(p).await {
            Ok(mut rd) => rd.next_entry().await.ok().flatten().is_some(),
            Err(_) => true,
        },
        Ok(_) => true,
        Err(_) => false,
    }
}

async fn taken_ports(state: &AppState) -> BTreeSet<u16> {
    let mut taken: BTreeSet<u16> = state
        .panel_db
        .with(|c| {
            let mut st = c.prepare("SELECT port FROM apps UNION SELECT upstream_port FROM sites WHERE upstream_port IS NOT NULL")?;
            let r = st.query_map([], |r| r.get::<_, i64>(0))?;
            r.collect::<rusqlite::Result<Vec<i64>>>()
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| u16::try_from(p).ok())
        .collect();
    if let Ok(mut rd) = tokio::fs::read_dir(UNIT_DIR).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("vps-app-") && n.ends_with(".service") {
                if let Ok(body) = tokio::fs::read_to_string(e.path()).await {
                    if let Some(p) = crate::handlers::apps::unit_port(&body) {
                        taken.insert(p);
                    }
                }
            }
        }
    }
    taken
}

async fn free_port(state: &AppState, want: u16, also: &BTreeSet<u16>) -> Option<u16> {
    let mut taken = taken_ports(state).await;
    taken.extend(also.iter().copied());
    let mut candidate = want;
    for _ in 0..2000 {
        let p = pick_port(candidate, &taken)?;
        if !crate::handlers::apps::port_held_by_other(p, "").await {
            return Some(p);
        }
        taken.insert(p);
        candidate = p;
    }
    None
}

pub(crate) async fn pg_has(sql: &str) -> bool {
    crate::handlers::postgres::psql_query(sql).await.map(|s| s.trim() == "1").unwrap_or(false)
}

async fn app_here(state: &AppState, name: &str) -> bool {
    crate::handlers::apps::lookup_app(state, name).await.is_some()
        || exists(format!("{UNIT_DIR}/vps-app-{name}.service")).await
        || exists(format!("{APPS_ETC}/{name}.env")).await
        || exists(format!("/srv/apps/{name}")).await
}

async fn name_served(name: &str) -> bool {
    exists(format!("{SITES_ENABLED}/{name}")).await
        || exists(format!("{SITES_ENABLED}/site-{name}")).await
        || exists(format!("{SITES_AVAILABLE}/{name}")).await
        || exists(format!("{SITES_AVAILABLE}/site-{name}")).await
}

async fn redirects_here(name: &str) -> bool {
    non_empty_dir(Path::new(&format!("{REDIRECTS}/{name}"))).await
}

fn old_redirects(name: &str) -> String {
    format!("redirects or custom nginx settings for {name} are left here in {REDIRECTS}/{name}: move that folder away first")
}

fn old_certificate(domain: &str) -> String {
    format!("an older certificate for {domain} is here: it is kept while it is valid, otherwise the moved one replaces it")
}

async fn volume_here(a: &AppItem) -> Option<String> {
    for v in &a.docker_volumes {
        if exec::run("docker", ["volume", "inspect", v.as_str()]).await.is_ok() {
            return Some(v.clone());
        }
    }
    None
}

pub async fn checks(state: &AppState, m: &Manifest, resuming: bool) -> CheckResult {
    let mut r = CheckResult::default();
    if let Err(e) = check_manifest(m) {
        r.general.push(ck("general", "bundle", "block", e));
        return r;
    }
    if !m.panel.commit.is_empty() && !crate::snapshot::pull::knows_commit(&m.panel.commit).await {
        r.general.push(ck(
            "general",
            "version",
            "block",
            format!(
                "this panel is older than the sending one (it does not have commit {}): update this panel first",
                &m.panel.commit[..m.panel.commit.len().min(12)]
            ),
        ));
    }
    if !resuming && (state.tasks.any_live_with_prefix("transfers.") || state.tasks.any_live_with_prefix("snapshots.") || state.tasks.any_live_with_prefix("backups.")) {
        r.general.push(ck("general", "busy", "warn", "another transfer, snapshot or backup runs here now; this one waits for it"));
    }
    let free = crate::handlers::files::available_bytes(Path::new("/var/lib"));
    r.free_bytes = free;
    let need = m.total_bytes.saturating_mul(3) + 2 * 1024 * 1024 * 1024;
    match free {
        Some(f) if f < need => r.general.push(ck(
            "general",
            "disk",
            "block",
            format!(
                "not enough free disk space: about {} needed, {} free",
                crate::snapshot::export::human(need),
                crate::snapshot::export::human(f)
            ),
        )),
        None => r.general.push(ck("general", "disk", "warn", "free disk space could not be read")),
        _ => {}
    }
    let here = crate::snapshot::inventory::gather_platform().await;
    if !m.platform.arch.is_empty() && !here.arch.is_empty() && m.platform.arch != here.arch {
        r.general.push(ck(
            "general",
            "arch",
            "warn",
            format!("the sending server is {} and this one {}: apps with compiled parts need Install and Build again", m.platform.arch, here.arch),
        ));
    }
    let major = |v: &Option<String>| v.as_deref().map(|s| s.trim_start_matches('v').split('.').next().unwrap_or("").to_string());
    if m.apps.iter().any(|a| a.runtime == "node") && major(&m.platform.node) != major(&here.node) {
        r.general.push(ck(
            "general",
            "node",
            "warn",
            format!(
                "Node.js differs ({} there, {} here): if an app does not start, run its Install and Build",
                m.platform.node.clone().unwrap_or_else(|| "none".into()),
                here.node.clone().unwrap_or_else(|| "none".into())
            ),
        ));
    }
    if m.apps.iter().any(|a| a.runtime == "docker") && here.docker.is_none() {
        r.general.push(ck("general", "docker", "warn", "Docker is installed here first"));
    }
    if !m.postgres.is_empty() && here.postgres.is_none() {
        r.general.push(ck("general", "postgres", "warn", "PostgreSQL is installed here first"));
    }
    if m.postgres.iter().any(|p| p.vector) && !Path::new("/usr/share/postgresql").exists() {
        r.general.push(ck("general", "pgvector", "warn", "pgvector is installed here first"));
    }

    let mut blocked_sites = BTreeSet::new();
    for s in &m.sites {
        let mut c = ck("site", &s.domain, "ok", "can be installed");
        let row: bool = state
            .panel_db
            .with(|db| db.query_row("SELECT 1 FROM sites WHERE domain = ?1", [&s.domain], |_| Ok(true)))
            .unwrap_or(false);
        if row || name_served(&s.domain).await {
            c = ck("site", &s.domain, "block", format!("{} is served here already", s.domain));
        } else if s.mode == "folder" && non_empty_dir(Path::new(s.folder_path.as_deref().unwrap_or("/"))).await {
            c = ck("site", &s.domain, "block", format!("its folder {} is not empty here", s.folder_path.clone().unwrap_or_default()));
        } else if s.redirects && redirects_here(&s.domain).await {
            c = ck("site", &s.domain, "block", old_redirects(&s.domain));
        } else if s.cert && exists(format!("{CERTS}/{}", s.domain)).await {
            c = ck("site", &s.domain, "warn", old_certificate(&s.domain));
        }
        if c.level == "block" {
            blocked_sites.insert(s.domain.clone());
        }
        r.items.push(c);
    }

    let mut new_ports: BTreeSet<u16> = BTreeSet::new();
    for a in &m.apps {
        let mut c = ck("app", &a.name, "ok", "can be installed");
        if app_here(state, &a.name).await {
            c = ck("app", &a.name, "block", format!("an app named {} is here already", a.name));
        } else if !a.source_dir.is_empty() && non_empty_dir(Path::new(&a.source_dir)).await {
            c = ck("app", &a.name, "block", format!("its folder {} is not empty here", a.source_dir));
        } else if a.routed_by_site && blocked_sites.contains(&a.subdomain.to_ascii_lowercase()) {
            c = ck("app", &a.name, "block", format!("the site that routes it ({}) cannot be installed", a.subdomain));
        } else if !a.subdomain.is_empty() && !a.routed_by_site && name_served(&a.subdomain).await {
            c = ck("app", &a.name, "block", format!("{} is served here already", a.subdomain));
        } else if a.redirects && !a.routed_by_site && redirects_here(&a.subdomain).await {
            c = ck("app", &a.name, "block", old_redirects(&a.subdomain));
        } else if a.mirror && exists(format!("{MIRRORS}/{}.git", a.name)).await {
            c = ck("app", &a.name, "block", format!("a git mirror for {} is here already", a.name));
        } else if let Some(k) = &a.keypair {
            let kp = m.keypairs.iter().find(|x| &x.name == k);
            let here = tokio::fs::read_to_string(format!("{ROOT_SSH}/{k}.pub")).await.ok();
            if let (Some(kp), Some(here)) = (kp, here) {
                if here.trim() != kp.public_key.trim() {
                    c = ck("app", &a.name, "block", format!("a different deploy key named {k} is here already"));
                }
            }
        }
        if c.level == "ok" && a.cert && !a.routed_by_site && exists(format!("{CERTS}/{}", a.subdomain)).await {
            c = ck("app", &a.name, "warn", old_certificate(&a.subdomain));
        }
        if c.level != "block" && a.runtime == "docker" && here.docker.is_some() {
            if let Some(v) = volume_here(a).await {
                c = ck("app", &a.name, "block", format!("the Docker volume {v} is here already"));
            }
        }
        if c.level != "block" {
            match free_port(state, a.port, &new_ports).await {
                Some(p) if p != a.port => {
                    let before = if c.level == "warn" { format!("{}; ", c.message) } else { String::new() };
                    c.level = "warn".into();
                    c.message = format!("{before}port {} is taken here: it gets port {p}", a.port);
                    c.new_port = Some(p);
                    new_ports.insert(p);
                }
                Some(p) => {
                    new_ports.insert(p);
                }
                None => c = ck("app", &a.name, "block", "no free port is left here"),
            }
        }
        r.items.push(c);
    }

    let zones_here = crate::handlers::dns::list_zone_names(state).await.unwrap_or_default();
    for z in &m.zones {
        let c = if zones_here.iter().any(|h| h.eq_ignore_ascii_case(&z.name)) {
            ck("zone", &z.name, "block", format!("the DNS zone {} is here already", z.name))
        } else {
            ck("zone", &z.name, "ok", format!("{} record(s)", z.records))
        };
        r.items.push(c);
    }

    let pg_running = exec::run("systemctl", ["is-active", "--quiet", "postgresql"]).await.is_ok();
    for p in &m.postgres {
        let mut c = ck("postgres", &p.name, "ok", "can be installed");
        if pg_running && pg_has(&format!("SELECT 1 FROM pg_database WHERE datname = '{}'", p.name)).await {
            c = ck("postgres", &p.name, "block", format!("a PostgreSQL database {} is here already", p.name));
        } else if pg_running {
            let mut existing = Vec::new();
            for role in &p.roles {
                if pg_has(&format!("SELECT 1 FROM pg_roles WHERE rolname = '{role}'")).await {
                    existing.push(role.clone());
                }
            }
            if !existing.is_empty() {
                c = ck(
                    "postgres",
                    &p.name,
                    "warn",
                    format!("role(s) {} are here already and are kept as they are (their password here may differ)", existing.join(", ")),
                );
            }
        }
        r.items.push(c);
    }

    if !m.mariadb.is_empty() {
        let here: Vec<String> = match state.mariadb.pool().get_conn().await {
            Ok(mut conn) => conn.query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA").await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let users: Vec<(String, String)> = match state.mariadb.pool().get_conn().await {
            Ok(mut conn) => conn.query("SELECT User, Host FROM mysql.user").await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        for d in &m.mariadb {
            let c = if here.iter().any(|h| h == &d.name) {
                ck("mariadb", &d.name, "block", format!("a MariaDB database {} is here already", d.name))
            } else {
                let existing: Vec<&String> = d
                    .accounts
                    .iter()
                    .filter(|a| a.rsplit_once('@').is_some_and(|(u, h)| users.iter().any(|(uu, hh)| uu == u && hh.eq_ignore_ascii_case(h))))
                    .collect();
                if existing.is_empty() {
                    ck("mariadb", &d.name, "ok", "can be installed")
                } else {
                    ck(
                        "mariadb",
                        &d.name,
                        "warn",
                        format!(
                            "account(s) {} are here already: they keep their password and get access to this database",
                            existing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    )
                }
            };
            r.items.push(c);
        }
    }

    for k in m.keypairs.iter().filter(|k| k.picked) {
        let here = tokio::fs::read_to_string(format!("{ROOT_SSH}/{}.pub", k.name)).await.ok();
        let c = match here {
            Some(h) if h.trim() == k.public_key.trim() => ck("keypair", &k.name, "ok", "the same key pair is here already"),
            Some(_) => ck("keypair", &k.name, "block", format!("a different key pair named {} is here already", k.name)),
            None if exists(format!("{ROOT_SSH}/{}", k.name)).await => {
                ck("keypair", &k.name, "block", format!("a file {ROOT_SSH}/{} is here already", k.name))
            }
            None => ck("keypair", &k.name, "ok", "can be installed"),
        };
        r.items.push(c);
    }

    if !m.mail.is_empty() {
        let here: Option<(Vec<String>, Vec<String>)> = match crate::handlers::mail::mail_conn(state).await {
            Ok(mut conn) => {
                let d: Vec<String> = conn.query("SELECT name FROM virtual_domains").await.unwrap_or_default();
                let u: Vec<String> = conn.query("SELECT email FROM virtual_users").await.unwrap_or_default();
                Some((d, u))
            }
            Err(_) => None,
        };
        let mail_ready = here.is_some() && Path::new("/etc/postfix").is_dir() && crate::snapshot::import::has_cmd("dovecot").await;
        for d in &m.mail {
            let c = if !mail_ready {
                ck("mail", &d.name, "block", "the mail server is not set up here: set up mail on this server first")
            } else if let Some((domains, users)) = &here {
                let dkim_here = format!("{DKIM_DIR}/{}.default.key", d.name);
                if domains.iter().any(|x| x.eq_ignore_ascii_case(&d.name)) {
                    ck("mail", &d.name, "block", format!("{} is a mail domain here already", d.name))
                } else if let Some(b) = d.mailboxes.iter().find(|b| users.iter().any(|u| u.eq_ignore_ascii_case(&b.email))) {
                    ck("mail", &d.name, "block", format!("the mailbox {} is here already", b.email))
                } else if non_empty_dir(Path::new(&format!("{VMAIL}/{}", d.name))).await {
                    ck("mail", &d.name, "block", format!("{VMAIL}/{} is here already and not empty", d.name))
                } else if d.dkim && exists(&dkim_here).await {
                    let pubkey = crate::handlers::mail::ensure_dkim_key(&d.name).await.unwrap_or_default();
                    if pubkey == d.dkim_public {
                        ck("mail", &d.name, "ok", format!("{} mailbox(es); the same DKIM key is here already", d.mailboxes.len()))
                    } else {
                        ck("mail", &d.name, "block", format!("a different DKIM key for {} is here already", d.name))
                    }
                } else if d.cert && exists(format!("{CERTS}/mail.{}", d.name)).await {
                    ck("mail", &d.name, "warn", format!("{} mailbox(es); the mail certificate here is kept", d.mailboxes.len()))
                } else {
                    ck("mail", &d.name, "ok", format!("{} mailbox(es), {} forwarder(s)", d.mailboxes.len(), d.forwarders))
                }
            } else {
                ck("mail", &d.name, "block", "the mail server is not set up here")
            };
            r.items.push(c);
        }
    }

    for k in &m.ssh_keys {
        let name = ssh_item_name(k);
        let c = match crate::handlers::ssh::authorized_keys_path(&k.user) {
            Err(_) => ck("ssh", &name, "block", format!("there is no user {} here", k.user)),
            Ok(path) => {
                let body = crate::handlers::ssh::read_user_file(&path).await.unwrap_or_default();
                if crate::handlers::ssh::has_key_with_fingerprint(&body, &k.fingerprint).await {
                    ck("ssh", &name, "ok", format!("this key can log in as {} here already", k.user))
                } else {
                    ck("ssh", &name, "ok", format!("can log in as {} after the transfer", k.user))
                }
            }
        };
        r.items.push(c);
    }

    r.can_accept = !r.general.iter().any(|c| c.level == "block") && r.items.iter().any(|c| c.level != "block");
    r
}

pub fn ssh_item_name(k: &SshKeyItem) -> String {
    format!("{} {}", k.user, k.fingerprint)
}

pub async fn check(State(state): State<AppState>, Json(m): Json<Manifest>) -> AgentResult<Json<CheckResult>> {
    if m.sync_since.is_some() {
        return Err(AgentError::Invalid("a mail sync is not a transfer".into()));
    }
    Ok(Json(checks(&state, &m, false).await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullBody {
    pub id: String,
    pub url: String,
    pub secret: String,
}

pub async fn pull(State(state): State<AppState>, Json(req): Json<PullBody>) -> AgentResult<Json<TaskAccepted>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    let link = crate::snapshot::pull::link_id_for(&req.url, &PULL_DEST).map_err(AgentError::Invalid)?;
    if !crate::snapshot::pull::valid_secret(&req.secret) {
        return Err(AgentError::Invalid("the link's secret is missing or cut".into()));
    }
    super::source::refuse_overlap(&state)?;
    crate::snapshot::export::ensure_private_dir(Path::new(OUT_DIR)).await?;
    crate::snapshot::export::ensure_private_dir(Path::new(IN_DIR)).await?;
    let task = state.tasks.create_alone(&format!("transfers.pull:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let preq = PullReq { url: req.url.clone(), secret: req.secret.clone() };
        match crate::snapshot::pull::run(&preq, &link, &PULL_DEST, &task).await {
            Ok(()) => task.finish(true),
            Err(e) => {
                task.log(format!("the transfer was not pulled: {e}"));
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Journal {
    pub id: String,
    pub started_at: String,
    pub done: Vec<String>,
    pub finished: bool,
    pub discarding: bool,
    pub discarded: bool,
    pub skipped: BTreeMap<String, String>,
    pub ports: BTreeMap<String, u16>,
    pub uid_names: BTreeMap<u32, String>,
    pub gid_names: BTreeMap<u32, String>,
    pub owners_set: bool,
    pub placed: Vec<String>,
    pub set_aside: Vec<String>,
    pub ssh_config_added: Vec<String>,
    pub apps_rows: Vec<String>,
    pub sites_rows: Vec<String>,
    pub redirect_ids: Vec<i64>,
    pub folder_ids: Vec<i64>,
    pub comments: Vec<String>,
    pub domain_rows: Vec<String>,
    pub maria_dbs: Vec<String>,
    pub maria_accounts: Vec<String>,
    pub pg_dbs: Vec<String>,
    pub pg_roles: Vec<String>,
    pub zone_ids: Vec<i64>,
    pub zones: Vec<String>,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
    pub loaded: Vec<String>,
    pub units: Vec<String>,
    pub mail_domains: Vec<String>,
    pub mail_vhosts: Vec<String>,
    pub ssh_added: Vec<(String, String)>,
    pub results: BTreeMap<String, String>,
    pub notes: Vec<String>,
}

fn stage(id: &str) -> PathBuf {
    Path::new(STAGE_DIR).join(id)
}

fn journal_path(id: &str) -> PathBuf {
    Path::new(STAGE_DIR).join(format!("{id}.journal.json"))
}

pub async fn load_journal(id: &str) -> Option<Journal> {
    let b = tokio::fs::read(journal_path(id)).await.ok()?;
    serde_json::from_slice(&b).ok()
}

async fn save_journal(j: &Journal) -> AgentResult<()> {
    crate::fs_atomic::write(&journal_path(&j.id), &serde_json::to_vec_pretty(j).unwrap_or_default(), 0o600).await
}

fn key(kind: &str, name: &str) -> String {
    format!("{kind}:{name}")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportBody {
    pub id: String,
    pub passphrase: String,
}

pub(super) fn open_error(e: sformat::OpenError) -> AgentError {
    match e {
        sformat::OpenError::Io(e) => AgentError::Io(e),
        other => AgentError::Invalid(other.to_string()),
    }
}

fn read_manifest_blocking(file: &Path, passphrase: &str) -> AgentResult<Manifest> {
    let f = std::fs::File::open(file)?;
    let mut ar = archive::open(BufReader::with_capacity(256 * 1024, f), passphrase).map_err(open_error)?;
    let mut entries = ar.entries()?;
    let mut first = entries
        .next()
        .ok_or_else(|| AgentError::Invalid("the transfer is empty".into()))??;
    if first.path()?.to_string_lossy() != sformat::MANIFEST {
        return Err(AgentError::Invalid("not a transfer (no manifest first)".into()));
    }
    if first.header().size().unwrap_or(0) > 16 * 1024 * 1024 {
        return Err(AgentError::Invalid("the manifest is too large".into()));
    }
    let mut text = String::new();
    first.read_to_string(&mut text)?;
    let m: Manifest = serde_json::from_str(&text).map_err(|e| AgentError::Invalid(format!("unreadable manifest: {e}")))?;
    check_manifest(&m).map_err(AgentError::Invalid)?;
    Ok(m)
}

pub async fn read_manifest(id: &str, passphrase: &str) -> AgentResult<Manifest> {
    let file = Path::new(IN_DIR).join(bundle_file(&bundle_name(id)));
    if !tokio::fs::symlink_metadata(&file).await.is_ok_and(|m| m.is_file()) {
        return Err(AgentError::Conflict("the transfer has not arrived here yet".into()));
    }
    let pass = passphrase.to_string();
    let m = tokio::task::spawn_blocking(move || read_manifest_blocking(&file, &pass))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("manifest: {e}")))??;
    if m.id != id {
        return Err(AgentError::Invalid("the bundle belongs to another transfer".into()));
    }
    Ok(m)
}

pub async fn manifest(Json(req): Json<ImportBody>) -> AgentResult<Json<Manifest>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    Ok(Json(read_manifest(&req.id, &req.passphrase).await?))
}

pub async fn import(State(state): State<AppState>, Json(req): Json<ImportBody>) -> AgentResult<Json<TaskAccepted>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    super::source::refuse_overlap(&state)?;
    let prior = load_journal(&req.id).await;
    if let Some(j) = &prior {
        if j.finished {
            return Err(AgentError::Conflict("this transfer is installed already".into()));
        }
        if j.discarding || j.discarded {
            return Err(AgentError::Conflict("this transfer was discarded".into()));
        }
    }
    let m = read_manifest(&req.id, &req.passphrase).await?;
    if m.sync_since.is_some() {
        return Err(AgentError::Invalid("a mail sync is not installed as a transfer".into()));
    }
    let c = checks(&state, &m, prior.is_some()).await;
    if let Some(b) = c.general.iter().find(|c| c.level == "block") {
        return Err(AgentError::Conflict(b.message.clone()));
    }
    crate::snapshot::export::ensure_private_dir(Path::new(STAGE_DIR)).await?;
    let mut j = prior.unwrap_or_else(|| Journal { id: req.id.clone(), started_at: chrono::Utc::now().to_rfc3339(), ..Default::default() });
    if !j.done.iter().any(|d| d == "checks") {
        for item in &c.items {
            if item.level == "block" {
                j.skipped.insert(key(&item.kind, &item.name), item.message.clone());
            }
            if let Some(p) = item.new_port {
                j.ports.insert(item.name.clone(), p);
            }
        }
        if !j.skipped.is_empty() {
            let skipped_keys: BTreeSet<String> = j.skipped.keys().cloned().collect();
            for a in &m.apps {
                if a.routed_by_site && skipped_keys.contains(&key("site", &a.subdomain)) {
                    j.skipped.entry(key("app", &a.name)).or_insert_with(|| "the site that routes it is not installed".into());
                }
            }
        }
        j.done.push("checks".into());
    }
    save_journal(&j).await?;
    let task = state.tasks.create_alone(&format!("transfers.import:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let result = Box::pin(run_import(&state, &m, &req.passphrase, &mut j, &task)).await;
        match result {
            Ok(()) => {
                j.finished = true;
                let _ = save_journal(&j).await;
                let _ = tokio::fs::remove_dir_all(stage(&j.id)).await;
                let name = bundle_name(&j.id);
                let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(bundle_file(&name))).await;
                let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(format!("{name}.json"))).await;
                for (k, v) in &j.results {
                    task.log(format!("{k}: {v}"));
                }
                for (k, v) in &j.skipped {
                    task.log(format!("{k}: not installed: {v}"));
                }
                for n in &j.notes {
                    task.log(format!("note: {n}"));
                }
                task.finish(true);
            }
            Err(e) => {
                let _ = save_journal(&j).await;
                task.log(format!("the transfer stopped: {e}"));
                task.log("install it again to continue from here, or discard what was installed");
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

const STEPS: [&str; 11] = ["packages", "unpack", "files", "panel", "mariadb", "postgres", "dns", "mail", "ssh", "docker", "start"];

async fn run_import(state: &AppState, m: &Manifest, passphrase: &str, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    for step in STEPS {
        if j.done.iter().any(|d| d == step) {
            task.log(format!("{step}: done earlier"));
            continue;
        }
        task.log(format!("== {step}"));
        match step {
            "unpack" => Box::pin(step_unpack(m, passphrase, j, task)).await?,
            "packages" => Box::pin(step_packages(state, m, j, task)).await?,
            "files" => Box::pin(step_files(state, m, j, task)).await?,
            "panel" => Box::pin(step_panel(state, m, j)).await?,
            "mariadb" => Box::pin(step_mariadb(state, m, j, task)).await?,
            "postgres" => Box::pin(step_postgres(m, j, task)).await?,
            "dns" => Box::pin(step_dns(state, m, j, task)).await?,
            "mail" => Box::pin(step_mail(state, m, j, task)).await?,
            "ssh" => Box::pin(step_ssh(m, j, task)).await?,
            "docker" => Box::pin(step_docker(m, j, task)).await?,
            "start" => Box::pin(step_start(state, m, j, task)).await?,
            _ => {}
        }
        j.done.push(step.to_string());
        save_journal(j).await?;
    }
    Ok(())
}

fn skipped(j: &Journal, kind: &str, name: &str) -> bool {
    j.skipped.contains_key(&key(kind, name))
}

fn unpack_blocking(file: &Path, passphrase: &str, dir: &Path, owned: &[PathBuf]) -> AgentResult<(BTreeMap<u32, String>, BTreeMap<u32, String>)> {
    let f = std::fs::File::open(file)?;
    let mut ar = archive::open(BufReader::with_capacity(256 * 1024, f), passphrase).map_err(open_error)?;
    ar.set_preserve_permissions(true);
    ar.set_preserve_ownerships(true);
    ar.set_unpack_xattrs(false);
    ar.set_overwrite(true);
    let mut users = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let mut index: Option<Index> = None;
    let mut first = true;
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let name = path.to_string_lossy().into_owned();
        if first {
            first = false;
            if name != sformat::MANIFEST {
                return Err(AgentError::Invalid("not a transfer (no manifest first)".into()));
            }
            continue;
        }
        if name == sformat::INDEX {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            index = serde_json::from_str(&text).ok();
            continue;
        }
        let allowed = if name.starts_with("fs/") || name == "fs" {
            entry_allowed(&path, owned)
                && (entry.header().entry_type().is_dir() || owned_or_below(&path, owned))
        } else {
            let top = name.split('/').next().unwrap_or("");
            matches!(top, "db" | "dns" | "img" | "mail") && !name.contains("..")
        };
        if !allowed {
            return Err(AgentError::Invalid(format!("the transfer holds a path none of its items own: {name}")));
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
        if !entry.unpack_in(dir)? {
            return Err(AgentError::Invalid(format!("the transfer holds a path outside its folders: {name}")));
        }
    }
    let index = index.filter(|i| i.completed).ok_or_else(|| AgentError::Invalid("the transfer is incomplete (no index at its end)".into()))?;
    for (entry, want) in &index.entries {
        let got = sformat::hash_file(&dir.join(entry))?;
        if got.sha256 != want.sha256 {
            return Err(AgentError::Invalid(format!("{entry} does not match its checksum: the transfer is damaged")));
        }
    }
    Ok((users, groups))
}

fn owned_or_below(entry: &Path, owned: &[PathBuf]) -> bool {
    let Ok(rest) = entry.strip_prefix("fs") else { return false };
    let abs = Path::new("/").join(rest);
    owned.iter().any(|p| abs == *p || abs.starts_with(p))
}

async fn step_unpack(m: &Manifest, passphrase: &str, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let dir = stage(&j.id);
    let _ = tokio::fs::remove_dir_all(&dir).await;
    crate::snapshot::export::ensure_private_dir(&dir).await?;
    let file = Path::new(IN_DIR).join(bundle_file(&bundle_name(&j.id)));
    let owned = owned_paths(m);
    let pass = passphrase.to_string();
    let d = dir.clone();
    let (users, groups) = tokio::task::spawn_blocking(move || unpack_blocking(&file, &pass, &d, &owned))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("unpack: {e}")))??;
    j.uid_names = users;
    j.gid_names = groups;
    let (jj, root) = (j.clone(), stage(&j.id).join("fs"));
    let unknown = tokio::task::spawn_blocking(move || remap(&root, &jj))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("owners: {e}")))?;
    if !unknown.is_empty() {
        let note = format!("owners unknown on this server, their files are given to root: {}", unknown.join(", "));
        task.log(note.clone());
        j.notes.push(note);
    }
    j.owners_set = true;
    Ok(())
}

async fn step_packages(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    use crate::snapshot::import::{has_cmd, install};
    let want_docker = m.apps.iter().any(|a| a.runtime == "docker" && !skipped(j, "app", &a.name));
    if want_docker && !has_cmd("docker").await {
        install(state, "docker", task).await?;
    }
    let want_pg = m.postgres.iter().any(|p| !skipped(j, "postgres", &p.name));
    if want_pg && !has_cmd("psql").await {
        install(state, "postgresql", task).await?;
    }
    if want_pg {
        let _ = exec::run("systemctl", ["start", "postgresql"]).await;
    }
    if m.postgres.iter().any(|p| p.vector && !skipped(j, "postgres", &p.name)) {
        let has = crate::handlers::postgres::pgvector_status().await.map(|s| s.0.available).unwrap_or(false);
        if !has {
            install(state, "pgvector", task).await?;
        }
    }
    Ok(())
}

fn uid_of(name: &str) -> Option<u32> {
    nix::unistd::User::from_name(name).ok().flatten().map(|u| u.uid.as_raw())
}

fn gid_of(name: &str) -> Option<u32> {
    nix::unistd::Group::from_name(name).ok().flatten().map(|g| g.gid.as_raw())
}

fn remap(root: &Path, j: &Journal) -> Vec<String> {
    let mut uids: BTreeMap<u32, u32> = BTreeMap::new();
    let mut gids: BTreeMap<u32, u32> = BTreeMap::new();
    let mut unknown = BTreeSet::new();
    let mut unknown_uids: BTreeMap<u32, &String> = BTreeMap::new();
    let mut unknown_gids: BTreeMap<u32, &String> = BTreeMap::new();
    let volumes = root.join(VOLUMES.trim_start_matches('/'));
    for (old, name) in &j.uid_names {
        match uid_of(name) {
            Some(n) => {
                uids.insert(*old, n);
            }
            None => {
                uids.insert(*old, 0);
                unknown_uids.insert(*old, name);
            }
        }
    }
    for (old, name) in &j.gid_names {
        match gid_of(name) {
            Some(n) => {
                gids.insert(*old, n);
            }
            None => {
                gids.insert(*old, 0);
                unknown_gids.insert(*old, name);
            }
        }
    }
    let root_entry = Root { path: root.to_path_buf(), children: crate::snapshot::plan::ChildFilter::All };
    crate::snapshot::plan::walk(&root_entry, &crate::snapshot::plan::Excludes::default(), &mut |f| {
        use crate::snapshot::plan::Found;
        use std::os::unix::fs::MetadataExt;
        let (p, meta) = match f {
            Found::Dir(p, m) | Found::File(p, m) | Found::Symlink(p, m) => (p, m),
            _ => return true,
        };
        if p.starts_with(&volumes) {
            return true;
        }
        unknown.extend(unknown_uids.get(&meta.uid()).map(|n| n.to_string()));
        unknown.extend(unknown_gids.get(&meta.gid()).map(|n| n.to_string()));
        let nu = uids.get(&meta.uid()).copied();
        let ng = gids.get(&meta.gid()).copied();
        if nu.is_some_and(|u| u != meta.uid()) || ng.is_some_and(|g| g != meta.gid()) {
            let _ = std::os::unix::fs::lchown(p, nu, ng);
        }
        true
    });
    unknown.into_iter().collect()
}

use crate::snapshot::plan::Root;

async fn place(path: &Path, j: &mut Journal) -> AgentResult<bool> {
    let staged = stage(&j.id).join("fs").join(path.strip_prefix("/").unwrap_or(path));
    let p = path.to_string_lossy().into_owned();
    let started = j.placed.contains(&p);
    if started && exists(path).await {
        return Ok(true);
    }
    if tokio::fs::symlink_metadata(&staged).await.is_err() {
        return Ok(false);
    }
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() && !non_empty_dir(path).await => {
            tokio::fs::remove_dir(path).await?;
        }
        Ok(_) => return Err(AgentError::Conflict(format!("{p} is here already"))),
        Err(_) => {}
    }
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            crate::fs_atomic::ensure_dir(parent, 0o755).await?;
        }
    }
    if !started {
        j.placed.push(p.clone());
        save_journal(j).await?;
    }
    if !j.owners_set {
        let (jj, from) = (j.clone(), staged.clone());
        let unknown = tokio::task::spawn_blocking(move || remap(&from, &jj)).await.unwrap_or_default();
        if !unknown.is_empty() {
            j.notes.push(format!("{p}: owners unknown on this server, given to root: {}", unknown.join(", ")));
        }
    }
    move_blocking(staged, path.to_path_buf()).await?;
    Ok(true)
}

async fn move_blocking(from: PathBuf, to: PathBuf) -> AgentResult<()> {
    tokio::task::spawn_blocking(move || crate::snapshot::import::move_path(&from, &to))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("move: {e}")))??;
    Ok(())
}

fn aside(id: &str, path: &str) -> PathBuf {
    stage(id).join("aside").join(path.trim_start_matches('/'))
}

async fn valid_certificate(dir: &Path) -> bool {
    exists(dir.join("privkey.pem")).await
        && crate::handlers::ssl::cert_expiry(&dir.join("fullchain.pem")).await.is_some_and(|(_, days)| days > 0)
}

fn keep_certificate(here_valid: bool, here: &[String], sent_valid: bool, sent: &[String]) -> bool {
    here_valid && (!sent_valid || sent.iter().all(|n| here.contains(n)))
}

async fn place_certificate(path: &Path, j: &mut Journal) -> AgentResult<bool> {
    let p = path.to_string_lossy().into_owned();
    if j.placed.contains(&p) || !exists(path).await {
        return place(path, j).await;
    }
    let staged = stage(&j.id).join("fs").join(path.strip_prefix("/").unwrap_or(path));
    if !exists(&staged).await {
        return Ok(false);
    }
    let here = crate::handlers::ssl::cert_san_names(&path.join("fullchain.pem")).await;
    let sent = crate::handlers::ssl::cert_san_names(&staged.join("fullchain.pem")).await;
    if keep_certificate(valid_certificate(path).await, &here, valid_certificate(&staged).await, &sent) {
        j.notes.push(format!("the certificate already here at {p} is kept"));
        return Ok(false);
    }
    if !j.set_aside.contains(&p) {
        j.set_aside.push(p.clone());
        save_journal(j).await?;
    }
    let old = aside(&j.id, &p);
    if let Some(parent) = old.parent() {
        crate::fs_atomic::ensure_dir(parent, 0o700).await?;
    }
    move_blocking(path.to_path_buf(), old).await?;
    place(path, j).await
}

async fn remove_placed(p: &str) -> std::io::Result<()> {
    crate::snapshot::import::remove_unfinished_move(Path::new(p))?;
    match tokio::fs::symlink_metadata(p).await {
        Ok(m) if m.is_dir() => tokio::fs::remove_dir_all(p).await,
        Ok(_) => tokio::fs::remove_file(p).await,
        Err(_) => Ok(()),
    }
}

async fn put_aside_back(p: &str, j: &mut Journal) -> AgentResult<()> {
    if !j.set_aside.iter().any(|x| x == p) {
        return Ok(());
    }
    let old = aside(&j.id, p);
    if exists(&old).await && !exists(p).await {
        move_blocking(old, PathBuf::from(p)).await?;
    }
    j.set_aside.retain(|x| x != p);
    Ok(())
}

fn used_by_others(path: &Path, m: &Manifest, j: &Journal) -> bool {
    let sites = m.sites.iter().filter(|s| !skipped(j, "site", &s.domain)).flat_map(site_paths);
    let mail = m.mail.iter().filter(|d| !skipped(j, "mail", &d.name)).flat_map(mail_paths);
    let apps = m.apps.iter().filter(|a| !skipped(j, "app", &a.name)).flat_map(app_paths);
    sites.chain(mail).chain(apps).any(|p| p.starts_with(path) || path.starts_with(&p))
}

async fn take_back(paths: &[PathBuf], m: &Manifest, j: &mut Journal) {
    for path in paths.iter().rev() {
        if used_by_others(path, m, j) {
            continue;
        }
        let p = path.to_string_lossy().into_owned();
        if j.placed.contains(&p) {
            if let Err(e) = remove_placed(&p).await {
                j.notes.push(format!("{p} could not be removed again: {e}"));
                continue;
            }
            j.placed.retain(|x| x != &p);
        }
        if let Err(e) = put_aside_back(&p, j).await {
            j.notes.push(format!("{p} could not be put back: {e}"));
        }
    }
}

fn own_unit(a: &AppItem, sent_unit: &str) -> AgentResult<String> {
    let command = crate::handlers::apps::start_command_of(sent_unit)
        .ok_or_else(|| AgentError::Invalid("its service file has no start command".into()))?;
    let command = crate::validate::clean_exec_start(&command)?;
    if a.source_dir.is_empty() || !crate::validate::is_unit_path(&a.source_dir) {
        return Err(AgentError::Invalid(format!("its folder {:?} cannot be used in a service", a.source_dir)));
    }
    crate::systemd_template::AppServiceTemplate {
        name: &a.name,
        working_dir: &a.source_dir,
        exec_start: &command,
        user: "apps",
        env_file: &format!("{APPS_ETC}/{}.env", a.name),
        port: a.port,
    }
    .render()
    .map_err(|e| AgentError::Other(anyhow::anyhow!("service file: {e}")))
}

fn own_docker_spec(sent: &str) -> AgentResult<crate::handlers::docker_apps::DockerSpec> {
    let spec = serde_json::from_str(sent)
        .map_err(|_| AgentError::Invalid("its Docker settings are not readable".into()))?;
    let spec = crate::handlers::docker_apps::normalize_spec(spec);
    crate::handlers::docker_apps::validate_spec(&spec)?;
    Ok(spec)
}

async fn staged_text(fs_root: &Path, path: &str) -> AgentResult<Option<String>> {
    let staged = fs_root.join(path.trim_start_matches('/'));
    match tokio::fs::symlink_metadata(&staged).await {
        Ok(m) if m.is_file() => Ok(Some(tokio::fs::read_to_string(&staged).await?)),
        Ok(_) => Err(AgentError::Invalid(format!("{path} is not a plain file in the transfer"))),
        Err(_) => Ok(None),
    }
}

async fn write_own_unit(fs_root: &Path, a: &AppItem, placed: &[String]) -> AgentResult<()> {
    let unit = format!("{UNIT_DIR}/vps-app-{}.service", a.name);
    if placed.contains(&unit) {
        return Ok(());
    }
    let sent = staged_text(fs_root, &unit)
        .await?
        .ok_or_else(|| AgentError::Invalid("its service file is missing from the transfer".into()))?;
    let body = if a.runtime == "docker" {
        let sent = staged_text(fs_root, &format!("{APPS_ETC}/{}.docker.json", a.name))
            .await?
            .ok_or_else(|| AgentError::Invalid("its Docker settings are missing from the transfer".into()))?;
        crate::handlers::docker_apps::unit_text(&a.name, a.port, &own_docker_spec(&sent)?)?
    } else {
        own_unit(a, &sent)?
    };
    crate::fs_atomic::write(&fs_root.join(unit.trim_start_matches('/')), body.as_bytes(), 0o644).await
}

fn own_host_block(name: &str, sent: &str) -> Option<String> {
    let mut lines = sent.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let first: Vec<&str> = lines.next()?.split_whitespace().collect();
    if !matches!(first.as_slice(), [host, alias] if host.eq_ignore_ascii_case("host") && *alias == name) {
        return None;
    }
    let word = |v: &str, extra: &str| {
        v.starts_with(|c: char| c.is_ascii_alphanumeric()) && v.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    let mut out = format!("Host {name}\n");
    for line in lines {
        let [keyword, value] = line.split_whitespace().collect::<Vec<_>>()[..] else { return None };
        let (keyword, ok) = match keyword.to_ascii_lowercase().as_str() {
            "hostname" => ("HostName", word(value, ".-")),
            "user" => ("User", word(value, "._-")),
            "port" => ("Port", value.parse::<u16>().is_ok_and(|p| p > 0)),
            "identitiesonly" => ("IdentitiesOnly", matches!(value, "yes" | "no")),
            "identityfile" => (
                "IdentityFile",
                value == format!("~/.ssh/{name}") || value == format!("{ROOT_SSH}/{name}"),
            ),
            _ => return None,
        };
        if !ok {
            return None;
        }
        out.push_str(&format!("  {keyword} {value}\n"));
    }
    Some(out)
}

async fn step_files(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    for s in &m.sites {
        if skipped(j, "site", &s.domain) {
            continue;
        }
        let mut failed = None;
        for p in site_paths(s) {
            let placed = if p.starts_with(CERTS) { place_certificate(&p, j).await } else { place(&p, j).await };
            if let Err(e) = placed {
                failed = Some(e.to_string());
                break;
            }
        }
        if let Some(e) = failed {
            task.log(format!("site {}: {e}", s.domain));
            j.skipped.insert(key("site", &s.domain), e);
            take_back(&site_paths(s), m, j).await;
        }
    }
    for k in &m.keypairs {
        let users: Vec<&AppItem> = m.apps.iter().filter(|a| a.keypair.as_deref() == Some(&k.name) && !skipped(j, "app", &a.name)).collect();
        if users.is_empty() && !(k.picked && !skipped(j, "keypair", &k.name)) {
            continue;
        }
        let pub_here = tokio::fs::read_to_string(format!("{ROOT_SSH}/{}.pub", k.name)).await.ok();
        if pub_here.as_deref().map(str::trim) == Some(k.public_key.trim()) {
            task.log(format!("deploy key {}: the same key is here already", k.name));
        } else if pub_here.is_some() || exists(format!("{ROOT_SSH}/{}", k.name)).await {
            for a in users {
                j.skipped.insert(key("app", &a.name), format!("a different deploy key named {} is here", k.name));
            }
            continue;
        } else {
            crate::fs_atomic::ensure_dir(Path::new(ROOT_SSH), 0o700).await?;
            let staged_ok = {
                let mut ok = true;
                for p in keypair_paths(k) {
                    let staged = stage(&j.id).join("fs").join(p.strip_prefix("/").unwrap_or(&p));
                    ok &= tokio::fs::symlink_metadata(&staged).await.is_ok_and(|m| m.is_file());
                }
                ok
            };
            if !staged_ok && !keypair_paths(k).iter().all(|p| j.placed.contains(&p.to_string_lossy().into_owned())) {
                for a in users {
                    j.skipped.insert(key("app", &a.name), format!("the deploy key {} is missing from the transfer", k.name));
                }
                continue;
            }
            for (i, p) in keypair_paths(k).iter().enumerate() {
                place(p, j).await?;
                let mode = if i == 0 { 0o600 } else { 0o644 };
                tokio::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).await?;
            }
            task.log(format!("deploy key {} added for root", k.name));
        }
        let cfg_path = PathBuf::from(format!("{ROOT_SSH}/config"));
        let cfg = tokio::fs::read_to_string(&cfg_path).await.unwrap_or_default();
        let has_block = crate::snapshot::import::host_blocks(&cfg).iter().any(|b| {
            b.lines().next().is_some_and(|l| l.split_whitespace().skip(1).collect::<Vec<_>>() == [k.name.as_str()])
        });
        let block = own_host_block(&k.name, &k.host_block);
        if !has_block && block.is_none() && !k.host_block.trim().is_empty() {
            j.notes.push(format!(
                "deploy key {}: its SSH settings hold more than a host, user, port and this key, so they were not copied. Add them to {ROOT_SSH}/config by hand if its apps have to update from Git.",
                k.name
            ));
        }
        if let (false, Some(block)) = (has_block, block) {
            let mut body = cfg.clone();
            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }
            body.push('\n');
            body.push_str(block.trim_end());
            body.push('\n');
            crate::fs_atomic::write(&cfg_path, body.as_bytes(), 0o600).await?;
            j.ssh_config_added.push(k.name.clone());
            save_journal(j).await?;
        }
    }
    for d in &m.mail {
        if skipped(j, "mail", &d.name) {
            continue;
        }
        let mut failed = None;
        for p in mail_paths(d) {
            if p.starts_with(CERTS) && exists(&p).await && !j.placed.contains(&p.to_string_lossy().into_owned()) {
                j.notes.push(format!("mail {}: the certificate here at {} is kept", d.name, p.display()));
                continue;
            }
            if p.starts_with(DKIM_DIR) && exists(&p).await {
                continue;
            }
            if p.starts_with(DKIM_DIR) {
                crate::fs_atomic::ensure_dir(Path::new(DKIM_DIR), 0o750).await?;
            }
            if let Err(e) = place(&p, j).await {
                failed = Some(e.to_string());
                break;
            }
        }
        if let Some(e) = failed {
            task.log(format!("mail {}: {e}", d.name));
            j.skipped.insert(key("mail", &d.name), e);
            take_back(&mail_paths(d), m, j).await;
        }
    }
    for a in &m.apps {
        if skipped(j, "app", &a.name) {
            continue;
        }
        if let Err(e) = write_own_unit(&stage(&j.id).join("fs"), a, &j.placed).await {
            task.log(format!("app {}: {e}", a.name));
            j.skipped.insert(key("app", &a.name), e.to_string());
            continue;
        }
        if a.unit_dropin {
            j.notes.push(format!(
                "app {}: the old server had extra service settings for it, which are not copied. Set them here again if it needs them.",
                a.name
            ));
        }
        let mut failed = None;
        for p in app_paths(a) {
            if p.starts_with(VOLUMES) || p.extension().is_some_and(|x| x == "d") && p.starts_with(UNIT_DIR) {
                continue;
            }
            let placed = if p.starts_with(CERTS) { place_certificate(&p, j).await } else { place(&p, j).await };
            if let Err(e) = placed {
                failed = Some(e.to_string());
                break;
            }
        }
        if let Some(e) = failed {
            task.log(format!("app {}: {e}", a.name));
            j.skipped.insert(key("app", &a.name), e);
            take_back(&app_paths(a), m, j).await;
            continue;
        }
        if let Some(&new) = j.ports.get(&a.name) {
            if new != a.port {
                apply_port(state, m, a, new).await?;
                task.log(format!("app {}: port {} -> {new}", a.name, a.port));
            }
        }
        if a.runtime == "docker" {
            if let Some(spec) = crate::handlers::docker_apps::read_config(&a.name).await {
                crate::handlers::docker_apps::write_unit(&a.name, *j.ports.get(&a.name).unwrap_or(&a.port), &spec).await?;
            }
        }
    }
    save_journal(j).await?;
    Ok(())
}

async fn step_mail(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let todo: Vec<&MailItem> = m.mail.iter().filter(|d| !skipped(j, "mail", &d.name)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let mut conn = crate::handlers::mail::mail_conn(state).await?;
    for d in todo {
        if j.mail_domains.contains(&d.name) {
            continue;
        }
        let path = stage(&j.id).join(format!("mail/{}.json", d.name));
        let saved: super::source::SavedMail = match tokio::fs::read(&path).await {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| AgentError::Invalid(format!("mail/{}.json: {e}", d.name)))?,
            Err(e) => return Err(AgentError::Invalid(format!("mail/{}.json is missing: {e}", d.name))),
        };
        if saved.name != d.name {
            return Err(AgentError::Invalid(format!("mail/{}.json is for another domain", d.name)));
        }
        let suffix = format!("@{}", d.name);
        if let Some(u) = saved.users.iter().find(|u| !u.email.strip_suffix(&suffix).is_some_and(mail_local_ok)) {
            return Err(AgentError::Invalid(format!("mailbox {} does not belong to {}", u.email, d.name)));
        }
        if let Some((src, _)) = saved.aliases.iter().find(|(src, _)| !(src.ends_with(&suffix) || *src == suffix)) {
            return Err(AgentError::Invalid(format!("forwarder {src} does not belong to {}", d.name)));
        }
        let pref = match saved.ip_preference.as_str() {
            "ipv4" | "ipv6" | "default" => saved.ip_preference.clone(),
            _ => "default".to_string(),
        };
        let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
        let here: Option<i64> = tx.exec_first("SELECT id FROM virtual_domains WHERE name = ?", (&d.name,)).await?;
        if here.is_some() {
            drop(tx);
            j.skipped.insert(key("mail", &d.name), format!("{} is a mail domain here already", d.name));
            continue;
        }
        tx.exec_drop("INSERT INTO virtual_domains (name, ip_preference) VALUES (?, ?)", (&d.name, &pref)).await?;
        let id = tx.last_insert_id().unwrap_or(0) as i64;
        for u in &saved.users {
            tx.exec_drop(
                "INSERT INTO virtual_users (domain_id, email, password, quota_mb) VALUES (?, ?, ?, ?)",
                (id, &u.email, &u.password, u.quota_mb),
            )
            .await?;
        }
        for (src, dst) in &saved.aliases {
            tx.exec_drop("INSERT INTO virtual_aliases (domain_id, source, destination) VALUES (?, ?, ?)", (id, src, dst)).await?;
        }
        tx.commit().await?;
        j.mail_domains.push(d.name.clone());
        save_journal(j).await?;
        task.log(format!("mail {}: {} mailbox(es), {} forwarder(s)", d.name, saved.users.len(), saved.aliases.len()));

        let dkim = PathBuf::from(format!("{DKIM_DIR}/{}.default.key", d.name));
        if exists(&dkim).await {
            let _ = crate::fs_atomic::chmod(&dkim, 0o640).await;
        }
        let vhost = format!("{SITES_AVAILABLE}/mail.{}", d.name);
        let had_vhost = exists(&vhost).await;
        match crate::handlers::mail::ensure_mail_http_vhost(&d.name).await {
            Ok(()) if !had_vhost && exists(&vhost).await => {
                j.mail_vhosts.push(d.name.clone());
                save_journal(j).await?;
            }
            Ok(()) => {}
            Err(e) => j.notes.push(format!("mail {}: the helper site for its certificate was not set up: {e}", d.name)),
        }
        if let Some(n) = crate::handlers::mail_ip::domain_added(state, &d.name).await {
            j.notes.push(n);
        }
        if !m.zones.iter().any(|z| z.name.eq_ignore_ascii_case(&d.name)) {
            j.notes.push(format!(
                "mail {}: its DNS records were not changed; mail keeps arriving at the old server until its MX record points here",
                d.name
            ));
        }
        j.results.insert(key("mail", &d.name), format!("installed: {} mailbox(es)", saved.users.len()));
    }
    if let Err(e) = crate::handlers::ssl::regenerate_mail_sni(state).await {
        j.notes.push(format!("mail certificates: {e}"));
    }
    let _ = exec::run("systemctl", ["reload", "postfix"]).await;
    let _ = exec::run("systemctl", ["reload", "dovecot"]).await;
    Ok(())
}

async fn step_ssh(m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    for k in &m.ssh_keys {
        let name = ssh_item_name(k);
        if skipped(j, "ssh", &name) || j.ssh_added.iter().any(|(u, f)| *u == k.user && *f == k.fingerprint) {
            continue;
        }
        let path = match crate::handlers::ssh::authorized_keys_path(&k.user) {
            Ok(p) => p,
            Err(e) => {
                j.skipped.insert(key("ssh", &name), e.to_string());
                continue;
            }
        };
        let line = k.line.trim().to_string();
        let fp = crate::handlers::ssh::fingerprint(&line).await.unwrap_or_default();
        if fp != k.fingerprint {
            j.skipped.insert(key("ssh", &name), "the key does not match its fingerprint".into());
            continue;
        }
        let _guard = crate::handlers::ssh::lock_key_files().await;
        let mut body = crate::handlers::ssh::read_user_file(&path).await?;
        if crate::handlers::ssh::has_key_with_fingerprint(&body, &fp).await {
            j.results.insert(key("ssh", &name), "was here already".into());
            continue;
        }
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(&line);
        body.push('\n');
        if let Some(parent) = path.parent() {
            crate::fs_atomic::ensure_dir(parent, 0o700).await?;
        }
        j.ssh_added.push((k.user.clone(), fp.clone()));
        save_journal(j).await?;
        crate::fs_atomic::write(&path, body.as_bytes(), 0o600).await?;
        crate::handlers::ssh::chown_for_user(&k.user, &path)?;
        task.log(format!("login key {} {} added for {}", k.key_type, k.comment, k.user));
        j.results.insert(key("ssh", &name), "installed".into());
    }
    Ok(())
}

async fn apply_port(state: &AppState, m: &Manifest, a: &AppItem, new: u16) -> AgentResult<()> {
    let unit = PathBuf::from(format!("{UNIT_DIR}/vps-app-{}.service", a.name));
    if a.runtime == "node" {
        let body = tokio::fs::read_to_string(&unit).await.unwrap_or_default();
        crate::handlers::apps::write_unit_port(&unit, &body, new).await?;
        crate::handlers::apps::rewrite_env_file_port(&state.config, &a.name, new).await?;
    }
    let mut vhosts = Vec::new();
    if a.own_vhost {
        vhosts.push(PathBuf::from(format!("{SITES_AVAILABLE}/{}", a.subdomain)));
    }
    if a.routed_by_site {
        vhosts.push(PathBuf::from(format!("{SITES_AVAILABLE}/site-{}", a.subdomain)));
    }
    for v in vhosts {
        if let Ok(body) = tokio::fs::read_to_string(&v).await {
            let out = rewrite_port(&body, a.port, new);
            if out != body {
                crate::fs_atomic::write(&v, out.as_bytes(), 0o644).await?;
            }
        }
    }
    let _ = m;
    Ok(())
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let r = st.query_map([], |r| r.get::<_, String>(1))?;
    r.collect()
}

fn to_sql(v: &Value) -> rusqlite::types::Value {
    match v {
        Value::Null => rusqlite::types::Value::Null,
        Value::Bool(b) => rusqlite::types::Value::Integer(*b as i64),
        Value::Number(n) => n
            .as_i64()
            .map(rusqlite::types::Value::Integer)
            .or_else(|| n.as_f64().map(rusqlite::types::Value::Real))
            .unwrap_or(rusqlite::types::Value::Null),
        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
        other => rusqlite::types::Value::Text(other.to_string()),
    }
}

fn insert_row(conn: &rusqlite::Connection, table: &str, row: &Map<String, Value>, skip: &[&str]) -> rusqlite::Result<i64> {
    let cols = table_columns(conn, table)?;
    let keep: Vec<(&String, &Value)> = row.iter().filter(|(k, _)| cols.contains(k) && !skip.contains(&k.as_str())).collect();
    let names: Vec<String> = keep.iter().map(|(k, _)| format!("\"{}\"", k.replace('"', "\"\""))).collect();
    let marks: Vec<String> = (1..=keep.len()).map(|i| format!("?{i}")).collect();
    let values: Vec<rusqlite::types::Value> = keep.iter().map(|(_, v)| to_sql(v)).collect();
    conn.execute(
        &format!("INSERT INTO \"{table}\" ({}) VALUES ({})", names.join(", "), marks.join(", ")),
        rusqlite::params_from_iter(values),
    )?;
    Ok(conn.last_insert_rowid())
}

fn insert_site(conn: &rusqlite::Connection, domain: &str, row: &Map<String, Value>, redirects: &[Map<String, Value>]) -> rusqlite::Result<Vec<i64>> {
    let tx = conn.unchecked_transaction()?;
    drop_same_row(&tx, "sites", "domain", domain, row)?;
    tx.execute("DELETE FROM redirects WHERE domain = ?1 AND NOT EXISTS (SELECT 1 FROM sites WHERE domain = ?1)", [domain])?;
    insert_row(&tx, "sites", row, &[])?;
    let mut ids = Vec::new();
    for r in redirects {
        ids.push(insert_row(&tx, "redirects", r, &["id"])?);
    }
    tx.commit()?;
    Ok(ids)
}

fn insert_app(conn: &rusqlite::Connection, name: &str, row: &Map<String, Value>, comment: Option<&str>) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    drop_same_row(&tx, "apps", "name", name, row)?;
    insert_row(&tx, "apps", row, &["pre_restart_command"])?;
    if let Some(text) = comment {
        tx.execute("INSERT OR REPLACE INTO app_comments (name, comment) VALUES (?1, ?2)", rusqlite::params![name, text])?;
    }
    tx.commit()
}

fn drop_same_row(conn: &rusqlite::Connection, table: &str, column: &str, name: &str, row: &Map<String, Value>) -> rusqlite::Result<()> {
    let Some(created) = row.get("created_at").filter(|v| !v.is_null()) else { return Ok(()) };
    conn.execute(
        &format!("DELETE FROM \"{table}\" WHERE \"{column}\" = ?1 AND created_at = ?2"),
        rusqlite::params![name, to_sql(created)],
    )?;
    Ok(())
}

async fn step_panel(state: &AppState, m: &Manifest, j: &mut Journal) -> AgentResult<()> {
    let mut folder_ids: BTreeMap<String, i64> = BTreeMap::new();
    for f in &m.folders {
        if !m.apps.iter().any(|a| a.folder.as_deref() == Some(f) && !skipped(j, "app", &a.name)) {
            continue;
        }
        let found: Option<i64> = state.panel_db.with(|c| c.query_row("SELECT id FROM app_folders WHERE name = ?1", [f], |r| r.get(0))).ok();
        let id = match found {
            Some(id) => id,
            None => {
                let id = state.panel_db.with(|c| {
                    c.execute("INSERT INTO app_folders (name) VALUES (?1)", [f])?;
                    Ok(c.last_insert_rowid())
                })?;
                j.folder_ids.push(id);
                id
            }
        };
        folder_ids.insert(f.clone(), id);
    }
    for s in &m.sites {
        if skipped(j, "site", &s.domain) || j.sites_rows.contains(&s.domain) {
            continue;
        }
        let mut row = s.row.clone();
        if let Some(a) = m.apps.iter().find(|a| a.routed_by_site && a.subdomain.eq_ignore_ascii_case(&s.domain)) {
            if let Some(&p) = j.ports.get(&a.name) {
                if s.upstream_port == Some(a.port) {
                    row.insert("upstream_port".into(), Value::from(p));
                }
            }
        }
        let ids = state.panel_db.with(|c| insert_site(c, &s.domain, &row, &s.redirect_rows))?;
        j.sites_rows.push(s.domain.clone());
        j.redirect_ids.extend(ids);
        save_journal(j).await?;
    }
    for a in &m.apps {
        if skipped(j, "app", &a.name) || j.apps_rows.contains(&a.name) {
            continue;
        }
        let mut row = a.row.clone();
        if row.is_empty() {
            row.insert("name".into(), Value::from(a.name.clone()));
            row.insert("source_dir".into(), Value::from(a.source_dir.clone()));
            row.insert("subdomain".into(), Value::from(a.subdomain.clone()));
            row.insert("runtime".into(), Value::from(a.runtime.clone()));
            if !a.repo_url.is_empty() {
                row.insert("repo_url".into(), Value::from(a.repo_url.clone()));
            }
        }
        row.insert("name".into(), Value::from(a.name.clone()));
        row.insert("source_dir".into(), Value::from(a.source_dir.clone()));
        row.insert("port".into(), Value::from(*j.ports.get(&a.name).unwrap_or(&a.port)));
        row.insert("folder_id".into(), a.folder.as_ref().and_then(|f| folder_ids.get(f)).map(|id| Value::from(*id)).unwrap_or(Value::Null));
        state.panel_db.with(|c| insert_app(c, &a.name, &row, a.comment.as_deref()))?;
        j.apps_rows.push(a.name.clone());
        if a.comment.is_some() {
            j.comments.push(a.name.clone());
        }
        save_journal(j).await?;
    }
    for z in &m.zones {
        if skipped(j, "zone", &z.name) || z.row.is_empty() || j.domain_rows.contains(&z.name) {
            continue;
        }
        let exists: bool = state.panel_db.with(|c| c.query_row("SELECT 1 FROM domains WHERE name = ?1", [&z.name], |_| Ok(true))).unwrap_or(false);
        if !exists {
            state.panel_db.with(|c| insert_row(c, "domains", &z.row, &[]).map(|_| ()))?;
            j.domain_rows.push(z.name.clone());
        }
    }
    Ok(())
}

fn account_parts(acc: &str) -> Option<(String, String)> {
    let (u, h) = acc.rsplit_once('@')?;
    Some((u.to_string(), h.to_string()))
}

#[derive(Debug, PartialEq)]
enum Load {
    First,
    Again,
    Done,
}

fn next_load(j: &Journal, kind: &str, name: &str, started: bool) -> Load {
    let k = key(kind, name);
    if !started {
        Load::First
    } else if j.loaded.contains(&k) || j.results.contains_key(&k) {
        Load::Done
    } else {
        Load::Again
    }
}

async fn mark_loaded(j: &mut Journal, kind: &str, name: &str) -> AgentResult<()> {
    j.loaded.push(key(kind, name));
    j.results.insert(key(kind, name), "installed".into());
    save_journal(j).await
}

async fn step_mariadb(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let dir = stage(&j.id).join("db/mariadb");
    let todo: Vec<&MariaItem> = m.mariadb.iter().filter(|d| !skipped(j, "mariadb", &d.name)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    let here: Vec<(String, String)> = conn.query("SELECT User, Host FROM mysql.user").await?;
    drop(conn);
    for d in &todo {
        match next_load(j, "mariadb", &d.name, j.maria_dbs.contains(&d.name)) {
            Load::Done => continue,
            Load::Again => {
                task.log(format!("MariaDB database {}: it was not loaded to its end, so it is loaded again", d.name));
                let mut conn = state.mariadb.pool().get_conn().await?;
                conn.query_drop(format!("DROP DATABASE IF EXISTS `{}`", d.name.replace('`', "``"))).await?;
            }
            Load::First => {
                j.maria_dbs.push(d.name.clone());
                save_journal(j).await?;
            }
        }
        task.log(format!("loading MariaDB database {}", d.name));
        crate::snapshot::import::mariadb_file(&dir.join(format!("{}.sql.zst", d.name)), None).await?;
        mark_loaded(j, "mariadb", &d.name).await?;
    }
    let users = dir.join("users.sql");
    if users.exists() {
        for d in &todo {
            for acc in &d.accounts {
                if let Some((u, h)) = account_parts(acc) {
                    if !here.iter().any(|(uu, hh)| *uu == u && hh.eq_ignore_ascii_case(&h)) && !j.maria_accounts.contains(acc) {
                        j.maria_accounts.push(acc.clone());
                    }
                }
            }
        }
        save_journal(j).await?;
        let sql = tokio::fs::read_to_string(&users).await?;
        let kept: Vec<&str> = sql
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                if t.starts_with("--") || t.is_empty() {
                    return true;
                }
                todo.iter().flat_map(|d| d.accounts.iter()).any(|acc| {
                    account_parts(acc).is_some_and(|(u, h)| {
                        let quoted = crate::handlers::databases::quote_account(&u, &h);
                        t.contains(&quoted) || t.contains(&format!("`{u}`@`{h}`")) || t.contains(&format!("'{u}'@'{h}'"))
                    })
                })
            })
            .collect();
        exec::run_with_input("mariadb", ["--local-infile=0"], &(kept.join("\n") + "\n")).await?;
        task.log(format!("MariaDB accounts: {} added", j.maria_accounts.len()));
    }
    Ok(())
}

async fn step_postgres(m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let dir = stage(&j.id).join("db/postgres");
    let todo: Vec<&PgItem> = m.postgres.iter().filter(|p| !skipped(j, "postgres", &p.name)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let _ = exec::run("systemctl", ["start", "postgresql"]).await;
    let roles_file = dir.join("roles.sql");
    if roles_file.exists() {
        let wanted: BTreeSet<String> = todo.iter().flat_map(|p| p.roles.iter().cloned()).collect();
        let mut new_roles = Vec::new();
        for r in &wanted {
            if !pg_has(&format!("SELECT 1 FROM pg_roles WHERE rolname = '{r}'")).await {
                new_roles.push(r.clone());
            }
        }
        for r in &new_roles {
            if !j.pg_roles.contains(r) {
                j.pg_roles.push(r.clone());
            }
        }
        save_journal(j).await?;
        let sql = tokio::fs::read_to_string(&roles_file).await?;
        let keep: BTreeSet<String> = j.pg_roles.iter().cloned().collect();
        let mut out = String::new();
        for line in sql.lines() {
            match crate::snapshot::dumps::role_of(line) {
                Some(role) if keep.contains(&role) => {}
                Some(_) => continue,
                None => {
                    let t = line.trim_start();
                    if !(t.starts_with("SET ") || t.starts_with("--") || t.is_empty()) {
                        continue;
                    }
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        exec::run_with_input("runuser", ["-u", "postgres", "--", "psql", "-X", "-q"], &out).await?;
        task.log(format!("PostgreSQL roles: {} added", new_roles.len()));
    }
    for p in &todo {
        match next_load(j, "postgres", &p.name, j.pg_dbs.contains(&p.name)) {
            Load::Done => continue,
            Load::Again => {
                task.log(format!("PostgreSQL database {}: it was not restored to its end, so it is restored again", p.name));
                crate::handlers::postgres::psql_exec(&format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", p.name)).await?;
            }
            Load::First => {
                j.pg_dbs.push(p.name.clone());
                save_journal(j).await?;
            }
        }
        task.log(format!("restoring PostgreSQL database {}", p.name));
        let f = dir.join(format!("{}.dump", p.name)).to_string_lossy().into_owned();
        exec::run(
            "bash",
            ["-c", r#"runuser -u postgres -- pg_restore --create --exit-on-error -d postgres < "$1""#, "restore", f.as_str()],
        )
        .await?;
        mark_loaded(j, "postgres", &p.name).await?;
    }
    Ok(())
}

async fn insert_zone(conn: &mut mysql_async::Conn, z: &crate::snapshot::import::SavedZone) -> AgentResult<i64> {
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    let here: Option<i64> = tx.exec_first("SELECT id FROM domains WHERE name = ?", (&z.name,)).await?;
    if here.is_some() {
        return Err(AgentError::Conflict(format!("the DNS zone {} is here already", z.name)));
    }
    tx.exec_drop("INSERT INTO domains (name, type) VALUES (?, ?)", (&z.name, &z.kind)).await?;
    let id = tx.last_insert_id().unwrap_or(0) as i64;
    for r in z.records.iter().cloned() {
        tx.exec_drop(
            "INSERT INTO records (domain_id, name, type, content, ttl, prio, disabled, auth) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (id, r.name, r.kind, r.content, r.ttl, r.prio, r.disabled.unwrap_or(0), r.auth.unwrap_or(1)),
        )
        .await?;
    }
    for (kind, content) in z.meta.iter().cloned() {
        tx.exec_drop("INSERT INTO domainmetadata (domain_id, kind, content) VALUES (?, ?, ?)", (id, kind, content)).await?;
    }
    for k in z.keys.iter().cloned() {
        tx.exec_drop(
            "INSERT INTO cryptokeys (domain_id, flags, active, published, content) VALUES (?, ?, ?, ?, ?)",
            (id, k.flags, k.active, k.published.unwrap_or(1), k.content),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

async fn step_dns(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let todo: Vec<&ZoneItem> = m.zones.iter().filter(|z| !skipped(j, "zone", &z.name)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let mut conn = crate::handlers::dns::pdns_conn(state).await?;
    for z in &todo {
        if j.zones.contains(&z.name) {
            continue;
        }
        let path = stage(&j.id).join(format!("dns/{}.json", z.name));
        let saved: crate::snapshot::import::SavedZone = serde_json::from_slice(&tokio::fs::read(&path).await?)
            .map_err(|e| AgentError::Invalid(format!("zone {}: {e}", z.name)))?;
        if saved.name != z.name {
            return Err(AgentError::Invalid(format!("zone file for {} names {}", z.name, saved.name)));
        }
        let id = insert_zone(&mut conn, &saved).await?;
        j.zone_ids.push(id);
        j.zones.push(z.name.clone());
        save_journal(j).await?;
        task.log(format!("DNS zone {}: {} record(s)", z.name, saved.records.len()));
        j.results.insert(key("zone", &z.name), "installed".into());
    }
    drop(conn);
    let own = crate::handlers::dns::own_addrs(state).await;
    let pool = state.mariadb.pool();
    let old_v4: Vec<String> = m.source.ipv4.iter().cloned().collect();
    match &own.v4 {
        Some(v4) if !j.zone_ids.is_empty() && !old_v4.is_empty() => {
            let n = crate::snapshot::merge::move_zones_ipv4(pool, &j.zone_ids, &old_v4, v4, chrono::Utc::now()).await?;
            task.log(format!("DNS: {n} record(s) now point at {v4}"));
        }
        None if !j.zone_ids.is_empty() => j.notes.push("this server's IPv4 address is unknown: the moved zones still name the old server's".into()),
        _ => {}
    }
    if let (Some(old6), false) = (&m.source.ipv6, j.zone_ids.is_empty()) {
        let mut own2 = own.clone();
        if !own2.own_v6.contains(old6) {
            own2.own_v6.push(old6.clone());
        }
        own2.own_v4.extend(old_v4.iter().cloned());
        let mut conn = crate::handlers::dns::pdns_conn(state).await?;
        let mut on = Vec::new();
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
            j.notes.push(format!("this server has no IPv6 address: IPv6 was switched off in {}", on.join(", ")));
        }
    }
    for z in &j.zones {
        let _ = exec::run("pdnsutil", ["rectify-zone", z.as_str()]).await;
    }
    let _ = exec::run("pdns_control", ["rediscover"]).await;
    let _ = exec::run("pdns_control", ["purge"]).await;
    Ok(())
}

async fn step_docker(m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    for a in m.apps.iter().filter(|a| a.runtime == "docker") {
        if skipped(j, "app", &a.name) {
            continue;
        }
        let img = stage(&j.id).join(format!("img/{}.tar.zst", a.name));
        if a.docker_image && img.exists() && !j.images.contains(&a.name) {
            task.log(format!("loading Docker image for {}", a.name));
            let p = img.to_string_lossy().into_owned();
            exec::run("bash", ["-c", r#"set -o pipefail; zstd -dc "$1" | docker load"#, "load", p.as_str()]).await?;
            j.images.push(a.name.clone());
            save_journal(j).await?;
        }
        for v in &a.docker_volumes {
            let staged = stage(&j.id).join(format!("fs{VOLUMES}/{v}/_data"));
            if !staged.exists() {
                continue;
            }
            if !j.volumes.contains(v) {
                if exec::run("docker", ["volume", "inspect", v.as_str()]).await.is_ok() {
                    j.skipped.insert(key("app", &a.name), format!("the Docker volume {v} is here already"));
                    break;
                }
                j.volumes.push(v.clone());
                save_journal(j).await?;
            }
            exec::run("docker", ["volume", "create", "--label", &format!("vps-panel.app={}", a.name), v.as_str()]).await?;
            let mount = exec::run("docker", ["volume", "inspect", "-f", "{{.Mountpoint}}", v.as_str()]).await?.stdout.trim().to_string();
            let (from, to) = (staged.clone(), PathBuf::from(mount));
            tokio::task::spawn_blocking(move || crate::snapshot::import::move_children(&from, &to, true))
                .await
                .map_err(|e| AgentError::Other(anyhow::anyhow!("volume: {e}")))??;
            task.log(format!("Docker volume {v} filled"));
        }
    }
    Ok(())
}

async fn step_start(state: &AppState, m: &Manifest, j: &mut Journal, task: &TaskHandle) -> AgentResult<()> {
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    match crate::handlers::nginx::test_config().await {
        Ok(()) => {
            let _ = exec::run("systemctl", ["reload", "nginx"]).await;
        }
        Err(e) => {
            j.notes.push(format!("nginx refused its configuration ({e}); sites and apps are installed but not served until that is fixed"));
        }
    }
    for s in &m.sites {
        if !skipped(j, "site", &s.domain) {
            j.results.entry(key("site", &s.domain)).or_insert_with(|| "installed".into());
        }
    }
    for a in &m.apps {
        if skipped(j, "app", &a.name) {
            continue;
        }
        let unit = format!("vps-app-{}.service", a.name);
        if !j.units.contains(&unit) {
            j.units.push(unit.clone());
            save_journal(j).await?;
        }
        let port = *j.ports.get(&a.name).unwrap_or(&a.port);
        let moved = if port != a.port { format!(" on port {port} (was {})", a.port) } else { String::new() };
        if a.stopped {
            j.results.insert(key("app", &a.name), format!("installed{moved}, and left stopped as it was on the other server"));
            save_journal(j).await?;
            continue;
        }
        let _ = crate::handlers::apps::app_systemctl(&["enable"], &unit).await;
        if let Err(e) = crate::handlers::apps::app_systemctl(&["restart"], &unit).await {
            j.results.insert(key("app", &a.name), format!("installed{moved}, but it did not start: {e}"));
            continue;
        }
        let readiness = crate::handlers::apps::Readiness::Listening;
        match crate::handlers::apps::verify_unit_up(&unit, port, Duration::from_secs(45), readiness).await {
            Ok(()) => {
                j.results.insert(key("app", &a.name), format!("installed and running{moved}"));
            }
            Err(e) => {
                crate::handlers::apps::log_journal_tail(&unit, 40, task).await;
                j.results.insert(key("app", &a.name), format!("installed{moved}, but it does not answer yet: {e}"));
            }
        }
        save_journal(j).await?;
    }
    let _ = state;
    Ok(())
}

#[derive(Serialize)]
pub struct Status {
    pub id: String,
    pub arrived: bool,
    pub journal: Option<Journal>,
}

pub async fn status(AxPath(id): AxPath<String>) -> AgentResult<Json<Status>> {
    if !is_valid_id(&id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    let arrived = Path::new(IN_DIR).join(bundle_file(&bundle_name(&id))).is_file();
    Ok(Json(Status { id: id.clone(), arrived, journal: load_journal(&id).await }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscardBody {
    pub id: String,
}

const DISCARD_KIND: &str = "transfers.discard";
const DISCARD_GOES_ON: &str = "What was installed is still being removed in the background. Press Discard again in a few minutes to finish.";

pub async fn discard(State(state): State<AppState>, Json(req): Json<DiscardBody>) -> AgentResult<Json<OkResponse>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    if state.tasks.any_live_with_prefix(&format!("transfers.import:{}", req.id)) {
        return Err(AgentError::Conflict("the transfer is being installed; wait for it to stop".into()));
    }
    if state.tasks.any_live_with_prefix(&format!("{DISCARD_KIND}:{}", req.id)) {
        return Err(AgentError::Conflict(DISCARD_GOES_ON.into()));
    }
    let Some(j) = load_journal(&req.id).await else {
        let name = bundle_name(&req.id);
        let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(bundle_file(&name))).await;
        let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(format!("{name}.json"))).await;
        return Ok(Json(OkResponse::default()));
    };
    if j.finished {
        return Err(AgentError::Conflict("this transfer finished; remove its items one by one instead".into()));
    }
    let task = state.tasks.create_alone(&format!("{DISCARD_KIND}:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let work = tokio::spawn(async move {
        task.start();
        let result = Box::pin(run_discard(&state, j)).await;
        match &result {
            Ok(()) => task.log("everything the transfer installed here is removed"),
            Err(e) => task.log(e.to_string()),
        }
        task.finish(result.is_ok());
        result
    });
    crate::snapshot::import::finished_soon(work, DISCARD_GOES_ON).await?;
    Ok(Json(OkResponse::default()))
}

async fn run_discard(state: &AppState, mut j: Journal) -> AgentResult<()> {
    j.discarding = true;
    save_journal(&j).await?;
    let errors = Box::pin(undo(state, &mut j)).await;
    save_journal(&j).await?;
    if !errors.is_empty() {
        return Err(AgentError::Conflict(format!("some of it could not be removed: {}", errors.join("; "))));
    }
    j.discarded = true;
    save_journal(&j).await?;
    let _ = tokio::fs::remove_dir_all(stage(&j.id)).await;
    let name = bundle_name(&j.id);
    let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(bundle_file(&name))).await;
    let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(format!("{name}.json"))).await;
    Ok(())
}

async fn undo(state: &AppState, j: &mut Journal) -> Vec<String> {
    let mut errors = Vec::new();
    for unit in j.units.clone() {
        let _ = exec::run("systemctl", ["disable", "--now", unit.as_str()]).await;
    }
    for name in j.images.clone() {
        let _ = exec::run("docker", ["rm", "-f", &format!("vps-app-{name}")]).await;
        let _ = exec::run("docker", ["image", "rm", &format!("vps-app-{name}:current")]).await;
    }
    for v in j.volumes.clone() {
        match exec::run("docker", ["volume", "rm", "-f", v.as_str()]).await {
            Ok(_) => j.volumes.retain(|x| x != &v),
            Err(e) => errors.push(format!("volume {v}: {e}")),
        }
    }
    let _ = save_journal(j).await;
    if !j.zone_ids.is_empty() {
        match crate::handlers::dns::pdns_conn(state).await {
            Ok(mut conn) => {
                for id in j.zone_ids.clone() {
                    let mut ok = true;
                    for t in ["records", "domainmetadata", "cryptokeys", "comments"] {
                        if conn.exec_drop(format!("DELETE FROM {t} WHERE domain_id = ?"), (id,)).await.is_err() {
                            ok = false;
                        }
                    }
                    if ok && conn.exec_drop("DELETE FROM domains WHERE id = ?", (id,)).await.is_ok() {
                        j.zone_ids.retain(|x| *x != id);
                    } else {
                        errors.push(format!("DNS zone id {id}"));
                    }
                }
                let _ = exec::run("pdns_control", ["purge"]).await;
            }
            Err(e) => errors.push(format!("DNS: {e}")),
        }
    }
    for db in j.pg_dbs.clone() {
        let sql = format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)");
        match crate::handlers::postgres::psql_exec(&sql).await {
            Ok(()) => j.pg_dbs.retain(|x| x != &db),
            Err(e) => errors.push(format!("PostgreSQL {db}: {e}")),
        }
    }
    for r in j.pg_roles.clone() {
        if crate::handlers::postgres::psql_exec(&format!("DROP ROLE IF EXISTS \"{r}\"")).await.is_ok() {
            j.pg_roles.retain(|x| x != &r);
        } else {
            errors.push(format!("PostgreSQL role {r}"));
        }
    }
    if let Ok(mut conn) = state.mariadb.pool().get_conn().await {
        for db in j.maria_dbs.clone() {
            match conn.query_drop(format!("DROP DATABASE IF EXISTS `{}`", db.replace('`', "``"))).await {
                Ok(()) => j.maria_dbs.retain(|x| x != &db),
                Err(e) => errors.push(format!("MariaDB {db}: {e}")),
            }
        }
        for acc in j.maria_accounts.clone() {
            if let Some((u, h)) = account_parts(&acc) {
                let q = crate::handlers::databases::quote_account(&u, &h);
                if conn.query_drop(format!("DROP USER IF EXISTS {q}")).await.is_ok() {
                    j.maria_accounts.retain(|x| x != &acc);
                } else {
                    errors.push(format!("MariaDB account {acc}"));
                }
            }
        }
    } else if !j.maria_dbs.is_empty() || !j.maria_accounts.is_empty() {
        errors.push("MariaDB is not reachable".into());
    }
    let _ = save_journal(j).await;
    let apps = j.apps_rows.clone();
    let sites = j.sites_rows.clone();
    let redirects = j.redirect_ids.clone();
    let comments = j.comments.clone();
    let folders = j.folder_ids.clone();
    let domains = j.domain_rows.clone();
    let res = state.panel_db.with(|c| {
        for a in &apps {
            c.execute("DELETE FROM apps WHERE name = ?1", [a])?;
        }
        for n in &comments {
            c.execute("DELETE FROM app_comments WHERE name = ?1", [n])?;
        }
        for s in &sites {
            c.execute("DELETE FROM sites WHERE domain = ?1", [s])?;
        }
        for id in &redirects {
            c.execute("DELETE FROM redirects WHERE id = ?1", [id])?;
        }
        for d in &domains {
            c.execute("DELETE FROM domains WHERE name = ?1", [d])?;
        }
        for id in &folders {
            c.execute("DELETE FROM app_folders WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM apps WHERE folder_id = ?1)", [id])?;
        }
        Ok(())
    });
    match res {
        Ok(()) => {
            j.apps_rows.clear();
            j.sites_rows.clear();
            j.redirect_ids.clear();
            j.comments.clear();
            j.folder_ids.clear();
            j.domain_rows.clear();
        }
        Err(e) => errors.push(format!("panel records: {e}")),
    }
    let had_mail = !j.mail_domains.is_empty();
    if had_mail {
        match crate::handlers::mail::mail_conn(state).await {
            Ok(mut conn) => {
                for d in j.mail_domains.clone() {
                    let id: Option<i64> = conn.exec_first("SELECT id FROM virtual_domains WHERE name = ?", (&d,)).await.ok().flatten();
                    let mut ok = true;
                    if let Some(id) = id {
                        for t in ["virtual_aliases", "virtual_users"] {
                            ok &= conn.exec_drop(format!("DELETE FROM {t} WHERE domain_id = ?"), (id,)).await.is_ok();
                        }
                        ok &= conn.exec_drop("DELETE FROM virtual_domains WHERE id = ?", (id,)).await.is_ok();
                    }
                    if ok {
                        j.mail_domains.retain(|x| x != &d);
                    } else {
                        errors.push(format!("mail domain {d}"));
                    }
                }
            }
            Err(e) => errors.push(format!("mail: {e}")),
        }
    }
    if had_mail {
        let _ = crate::handlers::ssl::regenerate_mail_sni(state).await;
    }
    for d in j.mail_vhosts.clone() {
        let _ = tokio::fs::remove_file(format!("{SITES_ENABLED}/mail.{d}")).await;
        let _ = tokio::fs::remove_file(format!("{SITES_AVAILABLE}/mail.{d}")).await;
        j.mail_vhosts.retain(|x| x != &d);
    }
    for (user, fp) in j.ssh_added.clone() {
        let r = match crate::handlers::ssh::authorized_keys_path(&user) {
            Ok(path) => crate::handlers::ssh::drop_authorized_line(&path, &fp).await.map(|_| ()),
            Err(e) => Err(e),
        };
        match r {
            Ok(()) => j.ssh_added.retain(|(u, f)| !(*u == user && *f == fp)),
            Err(e) => errors.push(format!("login key of {user}: {e}")),
        }
    }
    let _ = save_journal(j).await;
    for p in j.placed.clone().into_iter().rev() {
        match remove_placed(&p).await {
            Ok(()) => j.placed.retain(|x| x != &p),
            Err(e) => errors.push(format!("{p}: {e}")),
        }
    }
    for p in j.set_aside.clone() {
        if let Err(e) = put_aside_back(&p, j).await {
            errors.push(format!("{p}: {e}"));
        }
    }
    if !j.ssh_config_added.is_empty() {
        let cfg_path = PathBuf::from(format!("{ROOT_SSH}/config"));
        if let Ok(cfg) = tokio::fs::read_to_string(&cfg_path).await {
            let mut out = cfg.clone();
            for k in &j.ssh_config_added {
                for b in crate::snapshot::import::host_blocks(&cfg) {
                    if b.lines().next().is_some_and(|l| l.split_whitespace().skip(1).collect::<Vec<_>>() == [k.as_str()]) {
                        out = out.replace(&b, "");
                    }
                }
            }
            if out != cfg {
                let _ = crate::fs_atomic::write(&cfg_path, out.as_bytes(), 0o600).await;
            }
        }
        j.ssh_config_added.clear();
    }
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    if crate::handlers::nginx::test_config().await.is_ok() {
        let _ = exec::run("systemctl", ["reload", "nginx"]).await;
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENT: &str = "[Service]\nUser=other\nWorkingDirectory=/elsewhere\nExecStartPre=/usr/bin/id\nExecStart=/usr/bin/npm start\nNoNewPrivileges=false\n";

    fn shop(runtime: &str) -> AppItem {
        AppItem {
            name: "shop".into(),
            source_dir: "/srv/apps/shop".into(),
            port: 3001,
            runtime: runtime.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_moved_app_gets_this_servers_unit_with_only_its_start_command() {
        let unit = own_unit(&shop("node"), SENT).unwrap();
        for line in [
            "User=apps",
            "Group=apps",
            "WorkingDirectory=/srv/apps/shop",
            "EnvironmentFile=/etc/vps-panel/apps/shop.env",
            "Environment=PORT=3001",
            "ExecStart=/usr/bin/npm start",
            "NoNewPrivileges=true",
        ] {
            assert!(unit.lines().any(|l| l == line), "{line}");
        }
        assert!(!unit.contains("ExecStartPre") && !unit.contains("other") && !unit.contains("elsewhere"));
    }

    #[test]
    fn a_moved_app_with_a_start_command_this_panel_refuses_is_not_installed() {
        assert!(own_unit(&shop("node"), "[Service]\nExecStart=+/usr/bin/npm start\n").is_err());
        assert!(own_unit(&shop("node"), "[Service]\nUser=apps\n").is_err());
        let nowhere = AppItem { source_dir: String::new(), ..shop("node") };
        assert!(own_unit(&nowhere, SENT).is_err());
    }

    #[tokio::test]
    async fn the_unit_is_rewritten_before_it_is_put_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("etc/systemd/system/vps-app-shop.service");
        assert!(write_own_unit(dir.path(), &shop("node"), &[]).await.is_err());
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, SENT).unwrap();
        write_own_unit(dir.path(), &shop("node"), &[]).await.unwrap();
        let body = std::fs::read_to_string(&unit).unwrap();
        assert!(body.contains("User=apps") && !body.contains("User=other"));

        std::fs::write(&unit, SENT).unwrap();
        assert!(write_own_unit(dir.path(), &shop("docker"), &[]).await.is_err());
        let placed = ["/etc/systemd/system/vps-app-shop.service".to_string()];
        std::fs::remove_file(&unit).unwrap();
        write_own_unit(dir.path(), &shop("node"), &placed).await.unwrap();
    }

    #[test]
    fn a_database_that_was_not_loaded_to_its_end_is_loaded_again() {
        let mut j = Journal::default();
        assert_eq!(next_load(&j, "mariadb", "shop", false), Load::First);
        assert_eq!(next_load(&j, "mariadb", "shop", true), Load::Again);
        j.loaded.push("mariadb:shop".into());
        assert_eq!(next_load(&j, "mariadb", "shop", true), Load::Done);
        assert_eq!(next_load(&j, "postgres", "shop", true), Load::Again);
        j.results.insert("postgres:shop".into(), "installed".into());
        assert_eq!(next_load(&j, "postgres", "shop", true), Load::Done);
    }

    #[test]
    fn a_certificate_that_is_here_stays_only_while_it_is_valid_for_the_same_names() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (one, both) = (names(&["example.com"]), names(&["example.com", "www.example.com"]));
        assert!(keep_certificate(true, &both, true, &one));
        assert!(keep_certificate(true, &both, true, &both));
        assert!(!keep_certificate(true, &one, true, &both));
        assert!(!keep_certificate(false, &both, true, &both));
        assert!(!keep_certificate(false, &both, false, &both));
        assert!(keep_certificate(true, &one, false, &both));
    }

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn panel_tables() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE sites (domain TEXT PRIMARY KEY, mode TEXT, created_at TEXT);
             CREATE TABLE redirects (id INTEGER PRIMARY KEY, domain TEXT, source_path TEXT, UNIQUE (domain, source_path));
             CREATE TABLE apps (name TEXT PRIMARY KEY, port INTEGER, created_at TEXT);
             CREATE TABLE app_comments (name TEXT PRIMARY KEY, comment TEXT);",
        )
        .unwrap();
        c
    }

    fn count(c: &rusqlite::Connection, table: &str) -> i64 {
        c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn a_site_and_its_redirects_are_added_together_or_not_at_all() {
        let c = panel_tables();
        let site = row(serde_json::json!({"domain": "example.com", "mode": "proxy", "created_at": "2026-01-02 03:04:05"}));
        let old = row(serde_json::json!({"id": 7, "domain": "example.com", "source_path": "/old"}));
        let twice = [old.clone(), old.clone()];
        assert!(insert_site(&c, "example.com", &site, &twice).is_err());
        assert_eq!((count(&c, "sites"), count(&c, "redirects")), (0, 0));

        c.execute("INSERT INTO redirects (domain, source_path) VALUES ('example.com', '/old')", []).unwrap();
        let ids = insert_site(&c, "example.com", &site, std::slice::from_ref(&old)).unwrap();
        assert_eq!((count(&c, "sites"), count(&c, "redirects"), ids.len()), (1, 1, 1));
        insert_site(&c, "example.com", &site, std::slice::from_ref(&old)).unwrap();
        assert_eq!((count(&c, "sites"), count(&c, "redirects")), (1, 1));

        let other = row(serde_json::json!({"domain": "example.com", "mode": "proxy", "created_at": "2026-05-05 05:05:05"}));
        assert!(insert_site(&c, "example.com", &other, &[]).is_err());
        assert_eq!((count(&c, "sites"), count(&c, "redirects")), (1, 1));
    }

    #[test]
    fn an_app_row_left_by_an_unfinished_run_is_replaced() {
        let c = panel_tables();
        let app = row(serde_json::json!({"name": "shop", "port": 3001, "created_at": "2026-01-02 03:04:05"}));
        insert_app(&c, "shop", &app, Some("note")).unwrap();
        insert_app(&c, "shop", &app, Some("note")).unwrap();
        assert_eq!((count(&c, "apps"), count(&c, "app_comments")), (1, 1));
        let other = row(serde_json::json!({"name": "shop", "port": 3001, "created_at": "2026-05-05 05:05:05"}));
        assert!(insert_app(&c, "shop", &other, None).is_err());
    }

    #[test]
    fn a_journal_written_before_an_update_still_reads() {
        let j: Journal = serde_json::from_str(r#"{"id":"abc","done":["checks","unpack"],"maria_dbs":["shop"]}"#).unwrap();
        assert!(!j.owners_set && j.loaded.is_empty() && j.set_aside.is_empty());
        let a: AppItem = serde_json::from_str(r#"{"name":"shop"}"#).unwrap();
        assert!(!a.stopped);
    }

    #[test]
    fn a_folder_another_moved_item_uses_is_not_taken_back() {
        let app = |name: &str| AppItem { name: name.into(), source_dir: "/srv/apps/shared".into(), ..Default::default() };
        let m = Manifest { apps: vec![app("shop"), app("jobs")], ..Default::default() };
        let mut j = Journal::default();
        j.skipped.insert(key("app", "jobs"), "its certificate is here already".into());
        assert!(used_by_others(Path::new("/srv/apps/shared"), &m, &j));
        assert!(used_by_others(Path::new("/srv/apps/shared/public"), &m, &j));
        assert!(!used_by_others(Path::new("/etc/vps-panel/apps/jobs.env"), &m, &j));
        j.skipped.insert(key("app", "shop"), "its port is taken".into());
        assert!(!used_by_others(Path::new("/srv/apps/shared"), &m, &j));
    }

    #[tokio::test]
    async fn a_half_copied_folder_goes_with_the_path_it_was_for() {
        let dir = tempfile::tempdir().unwrap();
        let half = dir.path().join(".vps-panel-moving-shop");
        std::fs::create_dir_all(half.join("uploads")).unwrap();
        remove_placed(&dir.path().join("shop").to_string_lossy()).await.unwrap();
        assert!(!half.exists());
    }

    #[test]
    fn docker_settings_are_checked_like_a_new_apps() {
        assert!(own_docker_spec("{\"image\":\"louislam/uptime-kuma:1\",\"container_port\":3001}").is_ok());
        assert!(own_docker_spec("not json").is_err());
        assert!(own_docker_spec("{\"image\":\"a b\",\"container_port\":3001}").is_err());
    }

    #[test]
    fn a_deploy_key_brings_only_its_own_plain_host_settings() {
        let ours = "Host github-shop\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/github-shop\n  IdentitiesOnly yes\n";
        assert_eq!(own_host_block("github-shop", ours).as_deref(), Some(ours));
        assert_eq!(own_host_block("github-shop", &format!("# note\n{ours}\n")).as_deref(), Some(ours));
        for other in [
            "",
            "Host *\n  User git\n",
            "Host github-shop other\n  User git\n",
            "Host github-shop\n  IdentityFile ~/.ssh/another\n",
            "Host github-shop\n  HostName github.com extra\n",
            "Host github-shop\n  ForwardAgent yes\n",
            "Host github-shop\nHost github-other\n  User git\n",
        ] {
            assert_eq!(own_host_block("github-shop", other), None, "{other:?}");
        }
    }

    #[test]
    fn the_command_before_restart_is_not_taken_from_another_server() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE apps (name TEXT, port INTEGER, pre_restart_command TEXT);").unwrap();
        let row = serde_json::json!({"name": "shop", "port": 3001, "pre_restart_command": "npm run migrate"});
        insert_row(&c, "apps", row.as_object().unwrap(), &["pre_restart_command"]).unwrap();
        let kept: Option<String> = c.query_row("SELECT pre_restart_command FROM apps", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, None);
    }
}
