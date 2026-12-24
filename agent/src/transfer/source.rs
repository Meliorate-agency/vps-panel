use super::*;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::tasks::TaskHandle;
use crate::ipc::{OkResponse, TaskAccepted};
use crate::snapshot::archive::{SnapshotWriter, TreeStats};
use crate::snapshot::format::{self as sformat, EntryHash, Index};
use crate::snapshot::plan::{ChildFilter, Excludes, Root};
use crate::state::AppState;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use axum::Json;
use mysql_async::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

#[derive(Serialize, Default)]
pub struct InvApp {
    pub name: String,
    pub subdomain: String,
    pub port: u16,
    pub runtime: String,
    pub source_dir: String,
    pub postgres_hints: Vec<String>,
    pub mariadb_hints: Vec<String>,
    pub problem: Option<String>,
}

#[derive(Serialize, Default)]
pub struct InvSite {
    pub domain: String,
    pub mode: String,
    pub routes_app: Option<String>,
}

#[derive(Serialize, Default)]
pub struct InvDb {
    pub name: String,
    pub owner: Option<String>,
}

#[derive(Serialize, Default)]
pub struct InvMail {
    pub name: String,
    pub mailboxes: Vec<String>,
    pub forwarders: usize,
}

#[derive(Serialize, Default)]
pub struct InvKey {
    pub fingerprint: String,
    pub key_type: String,
    pub comment: String,
}

#[derive(Serialize, Default)]
pub struct InvSshUser {
    pub user: String,
    pub keys: Vec<InvKey>,
}

#[derive(Serialize, Default)]
pub struct Inventory {
    pub apps: Vec<InvApp>,
    pub sites: Vec<InvSite>,
    pub zones: Vec<String>,
    pub postgres: Vec<InvDb>,
    pub mariadb: Vec<InvDb>,
    pub mail: Vec<InvMail>,
    pub ssh_users: Vec<InvSshUser>,
    pub keypairs: Vec<String>,
    pub errors: Vec<String>,
}

pub(crate) async fn login_users() -> Vec<String> {
    let passwd = tokio::fs::read_to_string("/etc/passwd").await.unwrap_or_default();
    let mut out = vec!["root".to_string()];
    for line in passwd.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 7 {
            continue;
        }
        let uid: u32 = f[2].parse().unwrap_or(0);
        let shell = f[6];
        if (1000..65534).contains(&uid) && !shell.ends_with("nologin") && !shell.ends_with("false") && linux_user_ok(f[0]) {
            out.push(f[0].to_string());
        }
    }
    out
}

async fn authorized_keys_of(user: &str) -> Vec<(String, String)> {
    let Ok(path) = crate::handlers::ssh::authorized_keys_path(user) else { return Vec::new() };
    let body = crate::handlers::ssh::read_user_file(&path).await.unwrap_or_default();
    let mut out = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || !ssh_line_ok(t) {
            continue;
        }
        if let Ok(fp) = crate::handlers::ssh::fingerprint(t).await {
            if !fp.is_empty() {
                out.push((fp, t.to_string()));
            }
        }
    }
    out
}

async fn root_keypairs() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(ROOT_SSH).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(base) = n.strip_suffix(".pub") {
                if keypair_name_ok(base) && Path::new(&format!("{ROOT_SSH}/{base}")).is_file() {
                    out.push(base.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

pub(super) async fn mail_domains(state: &AppState) -> AgentResult<Vec<(i64, String, Vec<(String, i64)>, usize)>> {
    let mut conn = crate::handlers::mail::mail_conn(state).await?;
    let domains: Vec<(i64, String)> = conn.query("SELECT id, name FROM virtual_domains ORDER BY name").await?;
    let mut out = Vec::new();
    for (id, name) in domains {
        let boxes: Vec<(String, i64)> = conn.exec("SELECT email, quota_mb FROM virtual_users WHERE domain_id = ? ORDER BY email", (id,)).await?;
        let fwd: Option<i64> = conn.exec_first("SELECT COUNT(*) FROM virtual_aliases WHERE domain_id = ?", (id,)).await?;
        out.push((id, name, boxes, fwd.unwrap_or(0) as usize));
    }
    Ok(out)
}

async fn postgres_running() -> bool {
    exec::run("systemctl", ["is-active", "--quiet", "postgresql"]).await.is_ok()
}

async fn read_env(name: &str, docker: bool) -> Vec<(String, String)> {
    let body = tokio::fs::read_to_string(format!("{APPS_ETC}/{name}.env")).await.unwrap_or_default();
    crate::handlers::apps::parse_app_env(&body, docker).into_iter().map(|kv| (kv.key, kv.value)).collect()
}

fn site_rows(state: &AppState) -> Vec<(String, String, Option<u16>)> {
    state
        .panel_db
        .with(|c| {
            let mut st = c.prepare("SELECT domain, mode, upstream_port FROM sites ORDER BY domain")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<u16>>(2)?)))?;
            rows.collect()
        })
        .unwrap_or_default()
}

pub async fn inventory(State(state): State<AppState>) -> AgentResult<Json<Inventory>> {
    let mut inv = Inventory::default();
    let pg: Vec<InvDb> = if postgres_running().await {
        match crate::handlers::postgres::list_databases().await {
            Ok(Json(rows)) => rows.into_iter().map(|r| InvDb { name: r.name, owner: Some(r.owner) }).collect(),
            Err(e) => {
                inv.errors.push(format!("PostgreSQL: {e}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let maria: Vec<InvDb> = match crate::handlers::databases::list_databases(State(state.clone())).await {
        Ok(Json(rows)) => rows.into_iter().map(|r| InvDb { name: r.name, owner: None }).collect(),
        Err(e) => {
            inv.errors.push(format!("MariaDB: {e}"));
            Vec::new()
        }
    };
    let pg_names: Vec<String> = pg.iter().map(|d| d.name.clone()).collect();
    let maria_names: Vec<String> = maria.iter().map(|d| d.name.clone()).collect();
    let sites = site_rows(&state);
    match crate::handlers::apps::list(State(state.clone())).await {
        Ok(Json(rows)) => {
            for r in rows.into_iter().filter(|r| r.kind == "panel") {
                let env = read_env(&r.name, r.runtime == "docker").await;
                let (postgres_hints, mariadb_hints) = db_hints(&env, &pg_names, &maria_names);
                let problem = (!source_dir_ok(&r.source_dir)).then(|| {
                    format!("its folder {} is outside /srv/apps, /var/www and /home, which a transfer may write", r.source_dir)
                });
                inv.apps.push(InvApp {
                    name: r.name,
                    subdomain: r.subdomain,
                    port: r.port,
                    runtime: r.runtime,
                    source_dir: r.source_dir,
                    postgres_hints,
                    mariadb_hints,
                    problem,
                });
            }
        }
        Err(e) => inv.errors.push(format!("Apps: {e}")),
    }
    for (domain, mode, port) in sites {
        let routes_app = inv
            .apps
            .iter()
            .find(|a| a.subdomain.eq_ignore_ascii_case(&domain) || (mode == "port" && Some(a.port) == port && a.subdomain.is_empty()))
            .map(|a| a.name.clone());
        inv.sites.push(InvSite { domain, mode, routes_app });
    }
    match crate::handlers::dns::list_zone_names(&state).await {
        Ok(z) => inv.zones = z,
        Err(e) => inv.errors.push(format!("DNS: {e}")),
    }
    inv.postgres = pg;
    inv.mariadb = maria;
    match mail_domains(&state).await {
        Ok(rows) => {
            inv.mail = rows
                .into_iter()
                .map(|(_, name, boxes, forwarders)| InvMail { name, mailboxes: boxes.into_iter().map(|b| b.0).collect(), forwarders })
                .collect()
        }
        Err(e) => inv.errors.push(format!("Mail: {e}")),
    }
    for user in login_users().await {
        let keys = authorized_keys_of(&user).await;
        if keys.is_empty() {
            continue;
        }
        inv.ssh_users.push(InvSshUser {
            user,
            keys: keys
                .into_iter()
                .map(|(fingerprint, line)| {
                    let (key_type, comment) = crate::handlers::ssh::key_type_and_comment(&line);
                    InvKey { fingerprint, key_type, comment }
                })
                .collect(),
        });
    }
    inv.keypairs = root_keypairs().await;
    Ok(Json(inv))
}

fn row_map(conn: &rusqlite::Connection, sql: &str, key: &str) -> rusqlite::Result<Vec<Map<String, Value>>> {
    let mut st = conn.prepare(sql)?;
    let cols: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
    let rows = st.query_map([key], |r| {
        let mut m = Map::new();
        for (i, c) in cols.iter().enumerate() {
            let v = match r.get_ref(i)? {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => Value::from(n),
                rusqlite::types::ValueRef::Real(f) => Value::from(f),
                rusqlite::types::ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t).into_owned()),
                rusqlite::types::ValueRef::Blob(_) => Value::Null,
            };
            m.insert(c.clone(), v);
        }
        Ok(m)
    })?;
    rows.collect()
}

async fn du(paths: &[PathBuf]) -> u64 {
    let paths: Vec<PathBuf> = paths.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut total = 0u64;
        for p in &paths {
            let root = Root { path: p.clone(), children: ChildFilter::All };
            crate::snapshot::plan::walk(&root, &Excludes::default(), &mut |f| {
                if let crate::snapshot::plan::Found::File(_, m) = f {
                    total += m.len();
                }
                true
            });
        }
        total
    })
    .await
    .unwrap_or(0)
}

async fn vhost_is_apps(name: &str, sub: &str) -> bool {
    let Ok(body) = tokio::fs::read_to_string(format!("{SITES_AVAILABLE}/{sub}")).await else { return false };
    body.lines().next().map(str::trim) == Some(format!("# vps-app:{name}").as_str())
}

fn keypair_item(ssh_config: &str, name: &str) -> Option<KeypairItem> {
    if !keypair_name_ok(name) || !Path::new(&format!("{ROOT_SSH}/{name}")).is_file() {
        return None;
    }
    let public_key = std::fs::read_to_string(format!("{ROOT_SSH}/{name}.pub")).ok()?.trim().to_string();
    if public_key.is_empty() {
        return None;
    }
    Some(KeypairItem {
        name: name.to_string(),
        public_key,
        host_block: host_block(ssh_config, name).unwrap_or_default(),
        needed_by: Vec::new(),
        picked: false,
    })
}

fn host_block(config: &str, alias: &str) -> Option<String> {
    crate::snapshot::import::host_blocks(config).into_iter().find(|b| {
        b.lines().next().is_some_and(|first| {
            let mut words = first.split_whitespace();
            words.next().is_some_and(|w| w.eq_ignore_ascii_case("host")) && words.collect::<Vec<_>>() == [alias]
        })
    })
}

async fn pg_roles_of(db: &str) -> (String, Vec<String>, bool) {
    let owner = crate::handlers::postgres::psql_query(&format!(
        "SELECT r.rolname FROM pg_database d JOIN pg_roles r ON r.oid = d.datdba WHERE d.datname = '{db}'"
    ))
    .await
    .unwrap_or_default()
    .trim()
    .to_string();
    let granted = crate::handlers::postgres::psql_query(&format!(
        "SELECT DISTINCT r.rolname FROM pg_database d, aclexplode(d.datacl) a JOIN pg_roles r ON r.oid = a.grantee WHERE d.datname = '{db}'"
    ))
    .await
    .unwrap_or_default();
    let in_db = crate::handlers::postgres::psql_query_on_db(
        db,
        "SELECT DISTINCT r.rolname FROM pg_class c JOIN pg_roles r ON r.oid = c.relowner JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname NOT IN ('pg_catalog','information_schema')",
    )
    .await
    .unwrap_or_default();
    let mut roles = BTreeSet::new();
    for r in std::iter::once(owner.as_str()).chain(granted.lines()).chain(in_db.lines()) {
        let r = r.trim();
        if !r.is_empty() && !crate::handlers::postgres::is_reserved_user(r) && pg_name_ok(r) {
            roles.insert(r.to_string());
        }
    }
    let vector = crate::handlers::postgres::psql_query_on_db(db, "SELECT 1 FROM pg_extension WHERE extname = 'vector'")
        .await
        .unwrap_or_default()
        .trim()
        == "1";
    (owner, roles.into_iter().collect(), vector)
}

async fn pg_size(db: &str) -> u64 {
    crate::handlers::postgres::psql_query(&format!("SELECT pg_database_size('{db}')"))
        .await
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

async fn maria_accounts(state: &AppState, db: &str) -> AgentResult<(Vec<(String, String)>, u64)> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    let grants: Vec<(String, String, String)> = conn.query("SELECT Db, User, Host FROM mysql.db").await?;
    let mut out: Vec<(String, String)> = grants
        .into_iter()
        .filter(|(d, u, _)| d.replace('\\', "") == db && !crate::handlers::databases::is_reserved_user(u))
        .map(|(_, u, h)| (u, h))
        .collect();
    out.sort();
    out.dedup();
    let size: Option<Option<u64>> = conn
        .exec_first(
            "SELECT CAST(SUM(data_length + index_length) AS UNSIGNED) FROM information_schema.TABLES WHERE table_schema = ?",
            (db,),
        )
        .await?;
    Ok((out, size.flatten().unwrap_or(0)))
}

pub async fn build_manifest(state: &AppState, sel: &Selection) -> AgentResult<Manifest> {
    if sel.is_empty() {
        return Err(AgentError::Invalid("nothing is selected".into()));
    }
    if sel.count() > 500 {
        return Err(AgentError::Invalid("too many items for one transfer (500 at most)".into()));
    }
    let mut m = Manifest {
        kind: KIND.into(),
        format: FORMAT,
        created_at: chrono::Utc::now().to_rfc3339(),
        panel: crate::snapshot::inventory::panel_info().await,
        source: crate::snapshot::inventory::source(state).await,
        platform: crate::snapshot::inventory::gather_platform().await,
        ..Default::default()
    };
    let sites = site_rows(state);
    let mut site_names: BTreeMap<String, Option<String>> = sel.sites.iter().map(|s| (s.to_ascii_lowercase(), None)).collect();

    let ssh_config = tokio::fs::read_to_string(format!("{ROOT_SSH}/config")).await.unwrap_or_default();
    let mut keypairs: BTreeMap<String, KeypairItem> = BTreeMap::new();
    let mut folders = BTreeSet::new();

    let mut apps_seen = BTreeSet::new();
    let left_stopped = read_left_stopped(&left_stopped_file());
    for name in &sel.apps {
        crate::validate::validate_name(name)?;
        if !apps_seen.insert(name.clone()) {
            continue;
        }
        let Some((subdomain, port, source_dir)) = crate::handlers::apps::lookup_app(state, name).await else {
            return Err(AgentError::Invalid(format!("there is no app {name}")));
        };
        if !source_dir_ok(&source_dir) {
            return Err(AgentError::Invalid(format!(
                "app {name}: its folder {source_dir} is outside /srv/apps, /var/www and /home, which a transfer may write"
            )));
        }
        let docker = crate::handlers::docker_apps::read_config(name).await;
        let runtime = if docker.is_some() { "docker" } else { "node" };
        let unit = PathBuf::from(format!("{UNIT_DIR}/vps-app-{name}.service"));
        if !unit.is_file() {
            return Err(AgentError::Invalid(format!("app {name} has no service unit: deploy it once before moving it")));
        }
        let row = state
            .panel_db
            .with(|c| row_map(c, "SELECT * FROM apps WHERE name = ?1", name))
            .unwrap_or_default()
            .into_iter()
            .next()
            .unwrap_or_default();
        let folder: Option<String> = state
            .panel_db
            .with(|c| {
                c.query_row(
                    "SELECT f.name FROM apps a JOIN app_folders f ON f.id = a.folder_id WHERE a.name = ?1",
                    [name],
                    |r| r.get(0),
                )
            })
            .ok();
        if let Some(f) = &folder {
            folders.insert(f.clone());
        }
        let comment: Option<String> = state
            .panel_db
            .with(|c| c.query_row("SELECT comment FROM app_comments WHERE name = ?1", [name], |r| r.get(0)))
            .ok();
        let routed_by_site = !subdomain.is_empty() && sites.iter().any(|(d, _, _)| d.eq_ignore_ascii_case(&subdomain));
        if routed_by_site {
            site_names.entry(subdomain.to_ascii_lowercase()).or_insert_with(|| Some(format!("routes app {name}")));
        }
        let repo_url = crate::handlers::apps::stored_repo_url(state, name).unwrap_or_default();
        let keypair = repo_host(&repo_url).filter(|h| keypair_name_ok(h)).and_then(|h| {
            host_block(&ssh_config, &h)?;
            let item = keypair_item(&ssh_config, &h)?;
            keypairs.entry(h.clone()).or_insert(item).needed_by.push(name.clone());
            Some(h)
        });
        let mut docker_volumes = Vec::new();
        if let Some(spec) = &docker {
            for v in &spec.volumes {
                let vol = crate::handlers::docker_apps::volume_name(name, v);
                if Path::new(&format!("{VOLUMES}/{vol}/_data")).is_dir() {
                    docker_volumes.push(vol);
                }
            }
        }
        let unit = format!("vps-app-{name}.service");
        let stopped = !left_stopped.contains(name)
            && stopped_on_purpose(
                &crate::handlers::apps::unit_prop(&unit, "ActiveState").await,
                &crate::handlers::apps::unit_prop(&unit, "UnitFileState").await,
            );
        let mut item = AppItem {
            name: name.clone(),
            source_dir,
            port,
            subdomain: subdomain.clone(),
            runtime: runtime.into(),
            repo_url,
            folder,
            comment,
            row,
            docker_volumes,
            docker_image: docker.is_some(),
            own_vhost: !subdomain.is_empty() && vhost_is_apps(name, &subdomain).await,
            cert: !subdomain.is_empty() && Path::new(&format!("{CERTS}/{subdomain}")).is_dir(),
            redirects: !subdomain.is_empty() && Path::new(&format!("{REDIRECTS}/{subdomain}")).is_dir(),
            mirror: Path::new(&format!("{MIRRORS}/{name}.git")).is_dir(),
            unit_dropin: Path::new(&format!("{UNIT_DIR}/vps-app-{name}.service.d")).is_dir(),
            routed_by_site,
            keypair,
            stop_during_copy: sel.stop_apps.contains(name) || sel.keep_stopped.contains(name),
            keep_stopped: sel.keep_stopped.contains(name),
            stopped,
            ..Default::default()
        };
        item.bytes = du(&app_paths(&item)).await;
        m.apps.push(item);
    }

    for (domain, reason) in site_names {
        let Some((d, mode, upstream_port)) = sites.iter().find(|(d, _, _)| d.eq_ignore_ascii_case(&domain)).cloned() else {
            return Err(AgentError::Invalid(format!("there is no site {domain}")));
        };
        let row = state
            .panel_db
            .with(|c| row_map(c, "SELECT * FROM sites WHERE domain = ?1", &d))
            .unwrap_or_default()
            .into_iter()
            .next()
            .unwrap_or_default();
        let folder_path = row.get("folder_path").and_then(|v| v.as_str()).map(str::to_string);
        if mode == "folder" && !folder_path.as_deref().is_some_and(folder_path_ok) {
            return Err(AgentError::Invalid(format!(
                "site {d}: its folder is outside /srv, /var/www and /home, which a transfer may write"
            )));
        }
        let redirect_rows = state
            .panel_db
            .with(|c| row_map(c, "SELECT * FROM redirects WHERE domain = ?1", &d))
            .unwrap_or_default();
        let mut item = SiteItem {
            domain: d.clone(),
            mode,
            upstream_port,
            folder_path,
            row,
            redirect_rows,
            cert: Path::new(&format!("{CERTS}/{d}")).is_dir(),
            redirects: Path::new(&format!("{REDIRECTS}/{d}")).is_dir(),
            reason,
            ..Default::default()
        };
        item.bytes = du(&site_paths(&item)).await;
        m.sites.push(item);
    }

    if !sel.zones.is_empty() {
        let mut conn = crate::handlers::dns::pdns_conn(state).await?;
        for z in &sel.zones {
            let z = z.trim_end_matches('.').to_ascii_lowercase();
            let id: Option<i64> = conn.exec_first("SELECT id FROM domains WHERE name = ?", (&z,)).await?;
            let Some(id) = id else {
                return Err(AgentError::Invalid(format!("there is no DNS zone {z}")));
            };
            let records: Option<i64> = conn.exec_first("SELECT COUNT(*) FROM records WHERE domain_id = ?", (id,)).await?;
            let keys: Option<i64> = conn.exec_first("SELECT COUNT(*) FROM cryptokeys WHERE domain_id = ?", (id,)).await?;
            let row = state
                .panel_db
                .with(|c| row_map(c, "SELECT * FROM domains WHERE name = ?1", &z))
                .unwrap_or_default()
                .into_iter()
                .next()
                .unwrap_or_default();
            m.zones.push(ZoneItem {
                name: z,
                records: records.unwrap_or(0) as usize,
                dnssec: keys.unwrap_or(0) > 0,
                row,
                reason: None,
            });
        }
    }

    if !sel.postgres.is_empty() && !postgres_running().await {
        return Err(AgentError::Conflict("PostgreSQL is not running on this server".into()));
    }
    let mut pg_seen = BTreeSet::new();
    for db in &sel.postgres {
        if !pg_name_ok(db) || crate::handlers::postgres::is_reserved_db(db) {
            return Err(AgentError::Invalid(format!("PostgreSQL database {db:?} cannot be transferred")));
        }
        if !pg_seen.insert(db.clone()) {
            continue;
        }
        let (owner, roles, vector) = pg_roles_of(db).await;
        if owner.is_empty() {
            return Err(AgentError::Invalid(format!("there is no PostgreSQL database {db}")));
        }
        m.postgres.push(PgItem { name: db.clone(), owner, roles, vector, bytes: pg_size(db).await, reason: None });
    }
    let mut maria_seen = BTreeSet::new();
    for db in &sel.mariadb {
        if !maria_name_ok(db) || crate::handlers::databases::is_reserved_db(db) {
            return Err(AgentError::Invalid(format!("MariaDB database {db:?} cannot be transferred")));
        }
        if !maria_seen.insert(db.clone()) {
            continue;
        }
        let mut conn = state.mariadb.pool().get_conn().await?;
        let exists: Option<String> = conn
            .exec_first("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?", (db,))
            .await?;
        drop(conn);
        if exists.is_none() {
            return Err(AgentError::Invalid(format!("there is no MariaDB database {db}")));
        }
        let (accounts, bytes) = maria_accounts(state, db).await?;
        m.mariadb.push(MariaItem {
            name: db.clone(),
            accounts: accounts.into_iter().map(|(u, h)| format!("{u}@{h}")).collect(),
            bytes,
            reason: None,
        });
    }

    for k in &sel.keypairs {
        let Some(item) = keypair_item(&ssh_config, k) else {
            return Err(AgentError::Invalid(format!("there is no key pair {k:?} for root")));
        };
        keypairs.entry(k.clone()).or_insert(item).picked = true;
    }

    if !sel.mail.is_empty() {
        let all = mail_domains(state).await?;
        let mut seen = BTreeSet::new();
        for d in &sel.mail {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            if !seen.insert(d.clone()) {
                continue;
            }
            let Some((_, name, boxes, forwarders)) = all.iter().find(|(_, n, _, _)| *n == d) else {
                return Err(AgentError::Invalid(format!("there is no mail domain {d}")));
            };
            let key = PathBuf::from(format!("{DKIM_DIR}/{name}.default.key"));
            let dkim_public = if key.is_file() { crate::handlers::mail::ensure_dkim_key(name).await.unwrap_or_default() } else { String::new() };
            let mut item = MailItem {
                name: name.clone(),
                mailboxes: boxes.iter().map(|(email, quota_mb)| MailboxInfo { email: email.clone(), quota_mb: *quota_mb }).collect(),
                forwarders: *forwarders,
                dkim: !dkim_public.is_empty(),
                dkim_public,
                cert: Path::new(&format!("{CERTS}/mail.{name}")).is_dir(),
                ..Default::default()
            };
            if let Some(bad) = item.mailboxes.iter().find(|b| !b.email.rsplit_once('@').is_some_and(|(l, _)| mail_local_ok(l))) {
                return Err(AgentError::Invalid(format!("mailbox {} has a name a transfer cannot carry", bad.email)));
            }
            item.bytes = du(&mail_paths(&item)).await;
            m.mail.push(item);
        }
    }

    let mut key_seen = BTreeSet::new();
    for pick in &sel.ssh_keys {
        if !linux_user_ok(&pick.user) {
            return Err(AgentError::Invalid(format!("user name {:?} is not valid", pick.user)));
        }
        if !key_seen.insert((pick.user.clone(), pick.fingerprint.clone())) {
            continue;
        }
        let keys = authorized_keys_of(&pick.user).await;
        let Some((fingerprint, line)) = keys.into_iter().find(|(fp, _)| *fp == pick.fingerprint) else {
            return Err(AgentError::Invalid(format!("{} has no login key {}", pick.user, pick.fingerprint)));
        };
        let (key_type, comment) = crate::handlers::ssh::key_type_and_comment(&line);
        m.ssh_keys.push(SshKeyItem { user: pick.user.clone(), fingerprint, line, key_type, comment });
    }

    m.keypairs = keypairs.into_values().collect();
    m.folders = folders.into_iter().collect();
    m.total_bytes = m.apps.iter().map(|a| a.bytes).sum::<u64>()
        + m.sites.iter().map(|s| s.bytes).sum::<u64>()
        + m.postgres.iter().map(|p| p.bytes).sum::<u64>()
        + m.mariadb.iter().map(|d| d.bytes).sum::<u64>()
        + m.mail.iter().map(|d| d.bytes).sum::<u64>();
    for a in &m.apps {
        if a.stopped {
            m.warnings.push(format!(
                "app {}: it is stopped here, so it is installed on the other server but not started there",
                a.name
            ));
        }
        if a.runtime == "docker" && !a.docker_volumes.is_empty() && !a.stop_during_copy {
            m.warnings.push(format!(
                "app {}: its Docker volumes are copied while it runs; stop it during the copy if it keeps a database in them",
                a.name
            ));
        }
    }
    Ok(m)
}

pub async fn plan(State(state): State<AppState>, Json(sel): Json<Selection>) -> AgentResult<Json<Manifest>> {
    let mut m = build_manifest(&state, &sel).await?;
    m.id = "preview".into();
    Ok(Json(m))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportReq {
    pub id: String,
    pub passphrase: String,
    pub selection: Selection,
}

pub async fn export(State(state): State<AppState>, Json(req): Json<ExportReq>) -> AgentResult<Json<TaskAccepted>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    sformat::check_passphrase(&req.passphrase).map_err(AgentError::Invalid)?;
    refuse_overlap(&state)?;
    let name = bundle_name(&req.id);
    if Path::new(OUT_DIR).join(bundle_file(&name)).exists() {
        return Err(AgentError::Conflict("this transfer was packed already".into()));
    }
    let mut manifest = build_manifest(&state, &req.selection).await?;
    manifest.id = req.id.clone();
    check_manifest(&manifest).map_err(AgentError::Invalid)?;
    crate::snapshot::export::ensure_private_dir(Path::new(OUT_DIR)).await?;
    let task = state.tasks.create_alone(&format!("transfers.export:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let staging = Path::new(OUT_DIR).join(format!(".staging-{}", manifest.id));
        let result = run_export(&state, &manifest, &req.passphrase, &staging, &task).await;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        match result {
            Ok(()) => task.finish(true),
            Err(e) => {
                let _ = tokio::fs::remove_file(Path::new(OUT_DIR).join(format!("{}.part", bundle_file(&name)))).await;
                task.log(format!("the transfer was not packed: {e}"));
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

pub fn refuse_overlap(state: &AppState) -> AgentResult<()> {
    crate::snapshot::export::refuse_overlap(state)?;
    if state.tasks.any_live_with_prefix("transfers.") {
        return Err(AgentError::Conflict("another transfer is being packed or installed; wait for it to finish".into()));
    }
    Ok(())
}

pub(super) struct Staged {
    pub archive_path: String,
    pub path: PathBuf,
}

pub(crate) fn stopped_on_purpose(active: &str, enabled: &str) -> bool {
    enabled == "disabled" && matches!(active, "inactive" | "failed")
}

fn left_stopped_file() -> PathBuf {
    Path::new(OUT_DIR).join("apps-left-stopped.json")
}

fn read_left_stopped(file: &Path) -> BTreeSet<String> {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

async fn note_left_stopped(file: &Path, app: &str, left: bool) -> AgentResult<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.lock().await;
    let mut apps = read_left_stopped(file);
    let changed = if left { apps.insert(app.to_string()) } else { apps.remove(app) };
    if changed {
        crate::fs_atomic::write(file, &serde_json::to_vec(&apps).unwrap_or_default(), 0o600).await?;
    }
    Ok(())
}

pub(crate) async fn switched_by_a_person(app: &str) {
    if let Err(e) = note_left_stopped(&left_stopped_file(), app, false).await {
        tracing::warn!("app {app}: the note that a transfer left it stopped was not cleared: {e}");
    }
}

fn stopped_marker(id: &str) -> PathBuf {
    Path::new(OUT_DIR).join(format!("{STOPPED_MARKER}{id}.json"))
}

const STOPPED_MARKER: &str = ".stopped-";

async fn stop_for_copy(m: &Manifest, task: &TaskHandle) -> AgentResult<Vec<String>> {
    let mut running = Vec::new();
    for a in m.apps.iter().filter(|a| a.stop_during_copy) {
        let state = crate::handlers::apps::unit_prop(&format!("vps-app-{}.service", a.name), "ActiveState").await;
        if state == "inactive" || state == "failed" {
            task.log(format!("app {} is stopped already", a.name));
        } else {
            running.push(a.name.clone());
        }
    }
    if running.is_empty() {
        return Ok(running);
    }
    crate::fs_atomic::write(&stopped_marker(&m.id), &serde_json::to_vec(&running).unwrap_or_default(), 0o600).await?;
    for app in &running {
        task.log(format!("stopping app {app} for the copy"));
        if let Err(e) = unit_cmd("stop", app).await {
            task.log(format!("  could not stop it ({e}); it is copied while it runs"));
        }
    }
    Ok(running)
}

async fn run_again(m: &Manifest, running: &[String], packed: bool, task: &TaskHandle) {
    for a in m.apps.iter().filter(|a| a.stop_during_copy) {
        if a.keep_stopped && packed {
            match exec::run("systemctl", ["disable", "--now", &format!("vps-app-{}.service", a.name)]).await {
                Ok(_) => {
                    task.log(format!("app {} stays stopped here, as asked", a.name));
                    if running.contains(&a.name) {
                        if let Err(e) = note_left_stopped(&left_stopped_file(), &a.name, true).await {
                            task.log(format!("app {}: it could not be noted that this transfer stopped it: {e}", a.name));
                        }
                    }
                }
                Err(e) => task.log(format!("app {}: could not be kept stopped: {e}", a.name)),
            }
            continue;
        }
        if !running.contains(&a.name) {
            continue;
        }
        if let Err(e) = unit_cmd("start", &a.name).await {
            task.log(format!("app {}: could not start it again: {e}", a.name));
        } else {
            task.log(format!("app {} runs again here", a.name));
        }
    }
    let _ = tokio::fs::remove_file(stopped_marker(&m.id)).await;
}

pub async fn startup_cleanup() {
    let Ok(mut rd) = tokio::fs::read_dir(OUT_DIR).await else { return };
    let mut markers = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        if name.starts_with(STOPPED_MARKER) {
            markers.push(path);
        } else if name.starts_with(".staging-") {
            let _ = tokio::fs::remove_dir_all(&path).await;
        } else if name.ends_with(".part") {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
    for path in markers {
        let Ok(b) = tokio::fs::read(&path).await else { continue };
        let apps: Vec<String> = serde_json::from_slice(&b).unwrap_or_default();
        for app in &apps {
            match unit_cmd("start", app).await {
                Ok(()) => tracing::warn!("app {app} runs again after an interrupted transfer"),
                Err(e) => tracing::warn!("app {app} could not be started after an interrupted transfer: {e}"),
            }
        }
        let _ = tokio::fs::remove_file(&path).await;
    }
}

async fn unit_cmd(action: &str, app: &str) -> AgentResult<()> {
    exec::run("systemctl", [action, &format!("vps-app-{app}.service")]).await.map(|_| ())
}

async fn run_export(state: &AppState, m: &Manifest, passphrase: &str, staging: &Path, task: &TaskHandle) -> AgentResult<()> {
    crate::snapshot::export::ensure_private_dir(staging).await?;
    task.log(format!(
        "packing {} app(s), {} site(s), {} DNS zone(s), {} PostgreSQL and {} MariaDB database(s), {} mail domain(s), {} login key(s), {} key pair(s): about {}",
        m.apps.len(),
        m.sites.len(),
        m.zones.len(),
        m.postgres.len(),
        m.mariadb.len(),
        m.mail.len(),
        m.ssh_keys.len(),
        m.keypairs.len(),
        crate::snapshot::export::human(m.total_bytes)
    ));
    let free = crate::handlers::files::available_bytes(Path::new(OUT_DIR)).unwrap_or(u64::MAX);
    let need = m.total_bytes + 1024 * 1024 * 1024;
    if free < need {
        return Err(AgentError::Conflict(format!(
            "not enough free disk space to pack: {} needed, {} free",
            crate::snapshot::export::human(need),
            crate::snapshot::export::human(free)
        )));
    }
    let running = stop_for_copy(m, task).await?;
    let result = pack(state, m, passphrase, staging, task).await;
    run_again(m, &running, result.is_ok(), task).await;
    result
}

fn keep_role_lines(dump: &str, keep: &BTreeSet<String>) -> String {
    let mut out = String::new();
    for line in dump.lines() {
        let t = line.trim_start();
        if let Some(role) = crate::snapshot::dumps::role_of(line) {
            if !keep.contains(&role) {
                continue;
            }
        } else if t.starts_with("GRANT ") || t.starts_with("REVOKE ") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub(super) fn keep_grant(line: &str, dbs: &BTreeSet<String>) -> bool {
    let up = line.trim_start().to_ascii_uppercase();
    if up.starts_with("GRANT USAGE ON *.*") {
        return true;
    }
    let Some(i) = line.find(" ON `") else { return false };
    let rest = &line[i + 5..];
    let Some(end) = rest.find("`.") else { return false };
    let db = rest[..end].replace("``", "`").replace('\\', "");
    dbs.contains(&db)
}

async fn dump_databases(state: &AppState, m: &Manifest, staging: &Path, task: &TaskHandle) -> AgentResult<Vec<Staged>> {
    let mut staged = Vec::new();
    if !m.postgres.is_empty() {
        let keep: BTreeSet<String> = m.postgres.iter().flat_map(|p| p.roles.iter().cloned()).collect();
        let roles = exec::run("runuser", ["-u", "postgres", "--", "pg_dumpall", "--roles-only"]).await?;
        let p = staging.join("pg-roles.sql");
        crate::fs_atomic::write(&p, keep_role_lines(&roles.stdout, &keep).as_bytes(), 0o600).await?;
        staged.push(Staged { archive_path: "db/postgres/roles.sql".into(), path: p });
        for db in &m.postgres {
            task.log(format!("dumping PostgreSQL database {}", db.name));
            let out = staging.join(format!("pg-{}.dump", db.name));
            let target = out.to_string_lossy().into_owned();
            exec::run(
                "sh",
                ["-c", r#"umask 077 && runuser -u postgres -- pg_dump -Fc --create -- "$2" > "$1""#, "pg-dump", target.as_str(), db.name.as_str()],
            )
            .await?;
            staged.push(Staged { archive_path: format!("db/postgres/{}.dump", db.name), path: out });
        }
    }
    if !m.mariadb.is_empty() {
        let dbs: BTreeSet<String> = m.mariadb.iter().map(|d| d.name.clone()).collect();
        let mut conn = state.mariadb.pool().get_conn().await?;
        let mut sql = String::from("-- MariaDB accounts and grants (vps-panel transfer)\n");
        let mut done = BTreeSet::new();
        for d in &m.mariadb {
            for acc in &d.accounts {
                if !done.insert(acc.clone()) {
                    continue;
                }
                let Some((user, host)) = acc.rsplit_once('@') else { continue };
                let account = crate::handlers::databases::quote_account(user, host);
                let create: Option<String> = match conn.query_first(format!("SHOW CREATE USER {account}")).await {
                    Ok(v) => v,
                    Err(e) => {
                        task.log(format!("account {acc} skipped: {e}"));
                        continue;
                    }
                };
                let Some(create) = create else { continue };
                sql.push_str(&crate::snapshot::dumps::if_not_exists(&create));
                sql.push_str(";\n");
                let grants: Vec<String> = conn.query(format!("SHOW GRANTS FOR {account}")).await.unwrap_or_default();
                for g in grants {
                    if keep_grant(&g, &dbs) {
                        sql.push_str(&g);
                        sql.push_str(";\n");
                    } else if !g.to_ascii_uppercase().starts_with("GRANT PROXY") {
                        task.log(format!("account {acc}: a grant on something not transferred stays behind"));
                    }
                }
            }
        }
        drop(conn);
        let p = staging.join("mariadb-users.sql");
        crate::fs_atomic::write(&p, sql.as_bytes(), 0o600).await?;
        staged.push(Staged { archive_path: "db/mariadb/users.sql".into(), path: p });
        for d in &m.mariadb {
            task.log(format!("dumping MariaDB database {}", d.name));
            let out = staging.join(format!("mariadb-{}.sql.zst", d.name));
            crate::snapshot::dumps::dump_to_zst(
                &out,
                "mariadb-dump",
                &[
                    "--single-transaction",
                    "--quick",
                    "--lock-tables=0",
                    "--routines",
                    "--events",
                    "--triggers",
                    "--hex-blob",
                    "--databases",
                    d.name.as_str(),
                ],
            )
            .await?;
            staged.push(Staged { archive_path: format!("db/mariadb/{}.sql.zst", d.name), path: out });
        }
    }
    Ok(staged)
}

async fn save_zones(state: &AppState, m: &Manifest, staging: &Path) -> AgentResult<Vec<Staged>> {
    use crate::snapshot::import::{CryptoKeyRow, SavedZone, ZoneKey, ZoneRecord, ZoneRecordRow};
    let mut staged = Vec::new();
    if m.zones.is_empty() {
        return Ok(staged);
    }
    let mut conn = crate::handlers::dns::pdns_conn(state).await?;
    for z in &m.zones {
        let row: Option<(i64, String)> = conn.exec_first("SELECT id, type FROM domains WHERE name = ?", (&z.name,)).await?;
        let Some((id, kind)) = row else {
            return Err(AgentError::Conflict(format!("DNS zone {} is gone", z.name)));
        };
        let rows: Vec<ZoneRecordRow> = conn
            .exec("SELECT name, type, content, ttl, prio, disabled, auth FROM records WHERE domain_id = ?", (id,))
            .await?;
        let meta: Vec<(Option<String>, Option<String>)> =
            conn.exec("SELECT kind, content FROM domainmetadata WHERE domain_id = ?", (id,)).await?;
        let keys: Vec<CryptoKeyRow> =
            conn.exec("SELECT flags, active, published, content FROM cryptokeys WHERE domain_id = ?", (id,)).await?;
        let saved = SavedZone {
            id,
            name: z.name.clone(),
            kind,
            host: String::new(),
            records: rows.into_iter().map(ZoneRecord::from).collect(),
            meta,
            keys: keys.into_iter().map(|(flags, active, published, content)| ZoneKey { flags, active, published, content }).collect(),
        };
        let p = staging.join(format!("zone-{}.json", z.name));
        crate::fs_atomic::write(&p, &serde_json::to_vec_pretty(&saved).unwrap_or_default(), 0o600).await?;
        staged.push(Staged { archive_path: format!("dns/{}.json", z.name), path: p });
    }
    Ok(staged)
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SavedMail {
    pub name: String,
    pub ip_preference: String,
    pub users: Vec<SavedMailbox>,
    pub aliases: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SavedMailbox {
    pub email: String,
    pub password: String,
    pub quota_mb: i64,
}

async fn save_mail(state: &AppState, m: &Manifest, staging: &Path) -> AgentResult<Vec<Staged>> {
    let mut staged = Vec::new();
    if m.mail.is_empty() {
        return Ok(staged);
    }
    let mut conn = crate::handlers::mail::mail_conn(state).await?;
    for d in &m.mail {
        let row: Option<(i64, String)> = conn.exec_first("SELECT id, ip_preference FROM virtual_domains WHERE name = ?", (&d.name,)).await?;
        let Some((id, ip_preference)) = row else {
            return Err(AgentError::Conflict(format!("mail domain {} is gone", d.name)));
        };
        let users: Vec<(String, String, i64)> =
            conn.exec("SELECT email, password, quota_mb FROM virtual_users WHERE domain_id = ? ORDER BY email", (id,)).await?;
        let aliases: Vec<(String, String)> =
            conn.exec("SELECT source, destination FROM virtual_aliases WHERE domain_id = ? ORDER BY id", (id,)).await?;
        let saved = SavedMail {
            name: d.name.clone(),
            ip_preference,
            users: users.into_iter().map(|(email, password, quota_mb)| SavedMailbox { email, password, quota_mb }).collect(),
            aliases,
        };
        let p = staging.join(format!("mail-{}.json", d.name));
        crate::fs_atomic::write(&p, &serde_json::to_vec_pretty(&saved).unwrap_or_default(), 0o600).await?;
        staged.push(Staged { archive_path: format!("mail/{}.json", d.name), path: p });
    }
    Ok(staged)
}

async fn save_images(m: &Manifest, staging: &Path, task: &TaskHandle) -> AgentResult<Vec<Staged>> {
    let mut staged = Vec::new();
    for a in m.apps.iter().filter(|a| a.docker_image) {
        let tag = format!("vps-app-{}:current", a.name);
        task.log(format!("saving Docker image {tag}"));
        let out = staging.join(format!("img-{}.tar.zst", a.name));
        crate::snapshot::dumps::dump_to_zst(&out, "docker", &["save", tag.as_str()]).await?;
        staged.push(Staged { archive_path: format!("img/{}.tar.zst", a.name), path: out });
    }
    Ok(staged)
}

async fn pack(state: &AppState, m: &Manifest, passphrase: &str, staging: &Path, task: &TaskHandle) -> AgentResult<()> {
    let mut staged = dump_databases(state, m, staging, task).await?;
    staged.extend(save_zones(state, m, staging).await?);
    staged.extend(save_mail(state, m, staging).await?);
    staged.extend(save_images(m, staging, task).await?);
    let name = bundle_name(&m.id);
    let final_path = Path::new(OUT_DIR).join(bundle_file(&name));
    let part = Path::new(OUT_DIR).join(format!("{}.part", bundle_file(&name)));
    let roots: Vec<PathBuf> = owned_paths(m);
    let manifest = m.clone();
    let pass = passphrase.to_string();
    let staging_dir = staging.to_path_buf();
    let tracker = state.tasks.clone();
    let tid = task.id.clone();
    let part2 = part.clone();
    let (size, sha256) = tokio::task::spawn_blocking(move || {
        let log = |line: String| tracker.log_live(&tid, &line);
        write_bundle(&part2, &manifest, &pass, &staged, &roots, &staging_dir, &log)
    })
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("pack: {e}")))??;
    tokio::fs::rename(&part, &final_path).await?;
    let sidecar = sformat::Sidecar {
        name: name.clone(),
        kind: KIND.into(),
        format: FORMAT,
        size,
        sha256: sha256.clone(),
        created_at: m.created_at.clone(),
        panel_commit: m.panel.commit.clone(),
        origin: "local".into(),
        ..Default::default()
    };
    crate::fs_atomic::write(
        &Path::new(OUT_DIR).join(format!("{name}.json")),
        &serde_json::to_vec_pretty(&sidecar).unwrap_or_default(),
        0o600,
    )
    .await?;
    task.log(format!("packed {name}: {} (sha256 {sha256})", crate::snapshot::export::human(size)));
    Ok(())
}

pub(super) fn write_bundle(
    part: &Path,
    m: &Manifest,
    passphrase: &str,
    staged: &[Staged],
    roots: &[PathBuf],
    staging: &Path,
    log: &dyn Fn(String),
) -> AgentResult<(u64, String)> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(part)?;
    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1).saturating_sub(1).clamp(1, 4);
    let mut w = SnapshotWriter::new(io::BufWriter::with_capacity(1024 * 1024, file), passphrase, sformat::LOG_N, threads)?;
    w.copy_sqlite_via(staging.to_path_buf());
    let mut index = Index::default();
    index.warnings.extend(m.warnings.iter().cloned());
    w.append_bytes(sformat::MANIFEST, &serde_json::to_vec_pretty(m).map_err(io::Error::other)?)?;
    for s in staged {
        let hash: EntryHash = sformat::hash_file(&s.path)?;
        index.entries.insert(s.archive_path.clone(), hash);
        w.append_staged(&s.archive_path, &s.path)?;
        let _ = std::fs::remove_file(&s.path);
    }
    let excludes = Excludes::default();
    let mut stats = TreeStats::default();
    let mut last = std::time::Instant::now();
    for root in roots {
        let r = Root { path: root.clone(), children: ChildFilter::All };
        w.append_tree(&r, &excludes, &mut stats, &mut |bytes| {
            if last.elapsed().as_secs() >= 10 {
                last = std::time::Instant::now();
                let pct = (bytes * 100).checked_div(m.total_bytes).unwrap_or(0).min(99);
                log(format!("progress {pct}% | {} copied", crate::snapshot::export::human(bytes)));
            }
            Ok(())
        })?;
    }
    log(format!(
        "files: {} in {} entries{}{}",
        crate::snapshot::export::human(stats.bytes),
        stats.files,
        if stats.skipped > 0 { format!(", {} skipped", stats.skipped) } else { String::new() },
        if stats.changed > 0 { format!(", {} changed while copied", stats.changed) } else { String::new() },
    ));
    for n in &stats.notes {
        log(format!("  {n}"));
    }
    index.warnings.extend(stats.notes.iter().cloned());
    index.completed = true;
    index.finished_at = chrono::Utc::now().to_rfc3339();
    w.append_bytes(sformat::INDEX, &serde_json::to_vec_pretty(&index).map_err(io::Error::other)?)?;
    let (buffered, size, sha256) = w.finish()?;
    let file = buffered.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    Ok((size, sha256))
}

pub async fn bundle_file_get(AxPath(name): AxPath<String>, method: Method, headers: HeaderMap) -> AgentResult<Response> {
    if !is_valid_bundle_name(&name) {
        return Err(AgentError::Invalid("not a transfer name".into()));
    }
    let path = Path::new(OUT_DIR).join(bundle_file(&name));
    if !tokio::fs::symlink_metadata(&path).await.is_ok_and(|m| m.is_file()) {
        return Err(AgentError::NotFound);
    }
    let sidecar: Option<sformat::Sidecar> = tokio::fs::read(Path::new(OUT_DIR).join(format!("{name}.json")))
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let etag = match sidecar {
        Some(s) if !s.sha256.is_empty() => format!("\"{}\"", s.sha256),
        _ => return Err(AgentError::NotFound),
    };
    crate::snapshot::http_range::serve(&path, &method, &headers, &etag, &bundle_file(&name)).await
}

pub async fn bundle_info(AxPath(name): AxPath<String>) -> AgentResult<Json<sformat::Sidecar>> {
    if !is_valid_bundle_name(&name) {
        return Err(AgentError::Invalid("not a transfer name".into()));
    }
    let b = tokio::fs::read(Path::new(OUT_DIR).join(format!("{name}.json"))).await.map_err(|_| AgentError::NotFound)?;
    serde_json::from_slice(&b).map(Json).map_err(|_| AgentError::NotFound)
}

pub async fn bundle_delete(AxPath(name): AxPath<String>) -> AgentResult<Json<OkResponse>> {
    if !is_valid_bundle_name(&name) {
        return Err(AgentError::Invalid("not a transfer name".into()));
    }
    for dir in [OUT_DIR, IN_DIR] {
        let _ = tokio::fs::remove_file(Path::new(dir).join(bundle_file(&name))).await;
        let _ = tokio::fs::remove_file(Path::new(dir).join(format!("{name}.json"))).await;
        let _ = tokio::fs::remove_file(Path::new(dir).join(format!("{}.part", bundle_file(&name)))).await;
    }
    Ok(Json(OkResponse::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_grants_on_moved_databases_travel() {
        let dbs: BTreeSet<String> = ["shop".to_string(), "a_b".to_string()].into_iter().collect();
        assert!(keep_grant("GRANT USAGE ON *.* TO `shop`@`localhost` IDENTIFIED BY PASSWORD '*AB'", &dbs));
        assert!(keep_grant("GRANT ALL PRIVILEGES ON `shop`.* TO `shop`@`localhost`", &dbs));
        assert!(keep_grant("GRANT SELECT ON `a\\_b`.* TO `x`@`%`", &dbs));
        assert!(!keep_grant("GRANT ALL PRIVILEGES ON `other`.* TO `shop`@`localhost`", &dbs));
        assert!(!keep_grant("GRANT ALL PRIVILEGES ON *.* TO `shop`@`localhost`", &dbs));
    }

    #[test]
    fn only_the_roles_of_moved_databases_travel() {
        let dump = "SET default_transaction_read_only = off;\nCREATE ROLE shop;\nALTER ROLE shop WITH LOGIN PASSWORD 'SCRAM';\nCREATE ROLE other;\nALTER ROLE other WITH LOGIN;\nGRANT pg_read_all_data TO shop;\n";
        let keep: BTreeSet<String> = ["shop".to_string()].into_iter().collect();
        let out = keep_role_lines(dump, &keep);
        assert!(out.contains("CREATE ROLE shop;"));
        assert!(out.contains("ALTER ROLE shop WITH LOGIN PASSWORD"));
        assert!(!out.contains("other"));
        assert!(!out.contains("GRANT"));
        assert!(out.starts_with("SET "));
    }

    #[test]
    fn only_an_app_switched_off_on_the_panel_counts_as_stopped() {
        assert!(stopped_on_purpose("inactive", "disabled"));
        assert!(stopped_on_purpose("failed", "disabled"));
        for (active, enabled) in [("active", "enabled"), ("failed", "enabled"), ("inactive", "enabled"), ("active", "disabled"), ("", "")] {
            assert!(!stopped_on_purpose(active, enabled), "{active} {enabled}");
        }
    }

    #[tokio::test]
    async fn an_app_a_transfer_left_stopped_is_remembered_until_a_person_switches_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("apps-left-stopped.json");
        for app in ["shop", "blog", "shop"] {
            note_left_stopped(&file, app, true).await.unwrap();
        }
        assert_eq!(read_left_stopped(&file), ["blog".to_string(), "shop".to_string()].into());
        note_left_stopped(&file, "shop", false).await.unwrap();
        note_left_stopped(&file, "other", false).await.unwrap();
        assert_eq!(read_left_stopped(&file), ["blog".to_string()].into());
    }

    #[test]
    fn ssh_host_blocks_are_found_by_exact_alias() {
        let cfg = "Host github_shop\n  HostName github.com\n  IdentityFile ~/.ssh/github_shop\n\nHost github_shop2\n  HostName github.com\n";
        assert!(host_block(cfg, "github_shop").unwrap().contains("IdentityFile ~/.ssh/github_shop\n"));
        assert!(host_block(cfg, "github").is_none());
    }
}
