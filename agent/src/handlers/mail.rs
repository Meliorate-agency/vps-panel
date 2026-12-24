use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::dns;
use crate::ipc::OkResponse;
use crate::nginx_template::ACME_WEBROOT;
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use mysql_async::prelude::*;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const MAIL_DB: &str = "mail";
const PDNS_DB: &str = "pdns";
const DKIM_DIR: &str = "/var/lib/rspamd/dkim";
const DKIM_SELECTOR: &str = "default";
const MIN_PASSWORD: usize = 10;

#[cfg(unix)]
fn symlink(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(not(unix))]
fn symlink(_src: &std::path::Path, _dst: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlink only supported on unix",
    ))
}

static MAIL_INITIALIZED: AtomicBool = AtomicBool::new(false);
static MAIL_MIGRATED: AtomicBool = AtomicBool::new(false);
pub(crate) const MAIL_SCHEMA: &str = include_str!("mail_schema.sql");

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct CreateDomain {
    pub name: String,
    #[serde(default = "default_true")]
    pub issue_ssl: bool,
}

#[derive(Serialize)]
pub struct DomainRow {
    pub id: u32,
    pub name: String,
    pub mailboxes: u32,
    pub ip_preference: crate::handlers::mail_ip::Preference,
}

#[derive(Deserialize)]
pub struct CreateMailbox {
    pub email: String,
    pub password: Option<String>,
    #[serde(default = "default_quota")]
    pub quota_mb: u64,
}

fn default_quota() -> u64 {
    1024
}

#[derive(Deserialize)]
pub struct UpdateMailbox {
    pub password: Option<String>,
    pub quota_mb: Option<u64>,
}

#[derive(Serialize)]
pub struct MailboxRow {
    pub id: u32,
    pub email: String,
    pub quota_mb: u64,
}

#[derive(Serialize)]
pub struct MailboxListResp {
    pub server: String,
    pub mailboxes: Vec<MailboxRow>,
}

#[derive(Serialize)]
pub struct MailboxUsageResp {
    pub usage_bytes: u64,
    pub usage_mb: u64,
}

#[derive(Serialize)]
pub struct CreateMailboxResp {
    pub email: String,
    pub initial_password: String,
}

#[derive(Serialize)]
pub struct CreateDomainResp {
    pub name: String,
    pub dkim_status: String,
    pub records_published: bool,
    pub note: String,
    pub ssl_task_id: Option<String>,
}

#[derive(Serialize)]
pub struct MailSslResp {
    pub task_id: Option<String>,
    pub already_covered: bool,
}

pub(crate) async fn mail_conn(state: &AppState) -> AgentResult<mysql_async::Conn> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    match conn.query_drop(format!("USE `{MAIL_DB}`")).await {
        Ok(()) => {
            migrate_mail_schema(&mut conn).await;
            Ok(conn)
        }
        Err(e) if is_unknown_database(&e) => {
            ensure_mail_schema(state).await?;
            let mut conn = state.mariadb.pool().get_conn().await?;
            conn.query_drop(format!("USE `{MAIL_DB}`")).await?;
            Ok(conn)
        }
        Err(e) => Err(e.into()),
    }
}

async fn migrate_mail_schema(conn: &mut mysql_async::Conn) {
    if MAIL_MIGRATED.load(Ordering::Acquire) {
        return;
    }
    match conn
        .query_drop(
            "ALTER TABLE virtual_domains \
             ADD COLUMN IF NOT EXISTS ip_preference VARCHAR(8) NOT NULL DEFAULT 'default', \
             ADD COLUMN IF NOT EXISTS ip_forced TINYINT(1) NOT NULL DEFAULT 0",
        )
        .await
    {
        Ok(()) => MAIL_MIGRATED.store(true, Ordering::Release),
        Err(e) => tracing::warn!(error = %e, "could not add virtual_domains.ip_preference and ip_forced"),
    }
}

fn is_unknown_database(e: &mysql_async::Error) -> bool {
    matches!(
        e,
        mysql_async::Error::Server(mysql_async::ServerError { code: 1049, .. })
    )
}

async fn ensure_mail_schema(state: &AppState) -> AgentResult<()> {
    if MAIL_INITIALIZED.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    conn.query_drop(format!(
        "CREATE DATABASE IF NOT EXISTS `{MAIL_DB}` \
         CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
    ))
    .await?;
    conn.query_drop(format!("USE `{MAIL_DB}`")).await?;
    for stmt in MAIL_SCHEMA.split(";\n") {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        conn.query_drop(trimmed).await?;
    }
    MAIL_INITIALIZED.store(true, Ordering::Release);
    tracing::info!("mail schema bootstrapped");
    Ok(())
}

pub async fn list_domains(State(state): State<AppState>) -> AgentResult<Json<Vec<DomainRow>>> {
    let mut conn = mail_conn(&state).await?;
    let rows: Vec<(u32, String, String)> = conn
        .query("SELECT id, name, ip_preference FROM virtual_domains ORDER BY name")
        .await?;
    let mut out = Vec::new();
    for (id, name, ip_preference) in rows {
        let count: u32 = conn
            .exec_first(
                "SELECT COUNT(*) FROM virtual_users WHERE domain_id = ?",
                (id,),
            )
            .await?
            .unwrap_or(0);
        out.push(DomainRow {
            id,
            name,
            mailboxes: count,
            ip_preference: crate::handlers::mail_ip::Preference::from_db(&ip_preference),
        });
    }
    Ok(Json(out))
}

pub async fn create_domain(
    State(state): State<AppState>,
    Json(req): Json<CreateDomain>,
) -> AgentResult<Json<CreateDomainResp>> {
    let name = req.name.trim().trim_end_matches('.').to_lowercase();
    if !crate::validate::is_safe_subdomain(&name) {
        return Err(AgentError::Invalid(
            "mail domain must be a valid FQDN (lowercase letters, digits, hyphens and dots only; no '/', '..', spaces or newlines)".into(),
        ));
    }
    let mut conn = mail_conn(&state).await?;
    conn.exec_drop(
        "INSERT INTO virtual_domains (name) VALUES (?) ON DUPLICATE KEY UPDATE id = id",
        (&name,),
    )
    .await?;
    let created = conn.affected_rows() > 0;
    if created {
        if let Some(problem) = ensure_postmaster(&state, &name).await {
            tracing::warn!(domain = %name, "postmaster forwarder: {problem}");
        }
    }

    let (dkim_status, dkim_pubkey) = match ensure_dkim_key(&name).await {
        Ok(pubkey) => ("ok".to_string(), Some(pubkey)),
        Err(e) => (format!("failed: {e}"), None),
    };

    let mut records_published = false;
    let mut notes: Vec<String> = Vec::new();
    if let Some(pubkey) = dkim_pubkey {
        match publish_mail_records(&state, &name, &pubkey).await {
            Ok(Some(kept)) => {
                records_published = true;
                notes.extend(kept.into_iter().map(|note| format!("{note}.")));
            }
            Ok(None) => {
                notes.push(format!(
                    "DKIM key generated. Add zone '{name}' on the Domains page to auto-publish records."
                ));
            }
            Err(e) => {
                notes.push(format!("record publish failed: {e}"));
            }
        }
    }

    if let Err(e) = ensure_mail_http_vhost(&name).await {
        notes.push(format!("nginx mail.{name} helper vhost setup failed: {e}"));
        tracing::warn!(tenant = %name, error = %e, "mail acme helper vhost setup failed");
    }

    let ssl_task_id = if req.issue_ssl {
        crate::handlers::ssl::spawn_mail_cert_task(&state, &name).await
    } else {
        let _ = crate::handlers::ssl::regenerate_mail_sni(&state).await;
        None
    };

    if created {
        notes.extend(crate::handlers::mail_ip::domain_added(&state, &name).await);
    }

    Ok(Json(CreateDomainResp {
        name,
        dkim_status,
        records_published,
        note: notes.join(" ").trim().to_string(),
        ssl_task_id,
    }))
}

pub async fn ensure_ssl(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<MailSslResp>> {
    let name = name.trim().trim_end_matches('.').to_lowercase();
    if !crate::validate::is_safe_subdomain(&name) {
        return Err(AgentError::Invalid("invalid mail domain".into()));
    }
    let mut conn = mail_conn(&state).await?;
    let exists: Option<u32> = conn
        .exec_first("SELECT id FROM virtual_domains WHERE name = ?", (&name,))
        .await?;
    if exists.is_none() {
        return Err(AgentError::Conflict(format!(
            "{name} is not a mail domain yet - add it on the Mailboxes page first"
        )));
    }
    drop(conn);
    ensure_mail_http_vhost(&name).await?;
    let task_id = crate::handlers::ssl::spawn_mail_cert_task(&state, &name).await;
    let already_covered = task_id.is_none()
        && crate::handlers::ssl::mail_cert_plan(&state, &name).await
            == crate::handlers::ssl::MailCertPlan::Covered;
    Ok(Json(MailSslResp {
        task_id,
        already_covered,
    }))
}

pub(crate) async fn ensure_mail_http_vhost(tenant: &str) -> AgentResult<()> {
    let body = mail_helper_vhost_body(tenant);
    let vhost_path = PathBuf::from(format!("/etc/nginx/sites-available/mail.{tenant}"));
    let vhost_link = PathBuf::from(format!("/etc/nginx/sites-enabled/mail.{tenant}"));

    let existing = tokio::fs::read(&vhost_path).await.ok();
    let is_helper = is_mail_helper_vhost(existing.as_deref());
    let site_link = format!("/etc/nginx/sites-enabled/site-mail.{tenant}");
    if tokio::fs::symlink_metadata(&site_link).await.is_ok() {
        if is_helper {
            fs_atomic::remove_if_exists(&vhost_link).await?;
            fs_atomic::remove_if_exists(&vhost_path).await?;
            if crate::handlers::nginx::test_config().await.is_ok() {
                let _ = exec::run("systemctl", ["reload", "nginx"]).await;
            }
        }
        return Ok(());
    }
    if existing.is_some() && !is_helper {
        return Ok(());
    }

    let needs_write = match &existing {
        Some(bytes) => bytes.as_slice() != body.as_bytes(),
        None => true,
    };
    let needs_link = !vhost_link.exists();

    if !needs_write && !needs_link {
        return Ok(());
    }

    if needs_write {
        fs_atomic::write(&vhost_path, body.as_bytes(), 0o644).await?;
    }
    if needs_link {
        symlink(&vhost_path, &vhost_link).map_err(AgentError::Io)?;
    }

    if let Err(e) = crate::handlers::nginx::test_config().await {
        if needs_link {
            let _ = fs_atomic::remove_if_exists(&vhost_link).await;
        }
        if needs_write {
            if existing.is_none() {
                let _ = fs_atomic::remove_if_exists(&vhost_path).await;
            }
        }
        return Err(e);
    }
    exec::run("systemctl", ["reload", "nginx"]).await?;
    Ok(())
}

pub(crate) fn is_mail_helper_vhost(content: Option<&[u8]>) -> bool {
    content.is_some_and(|c| c.starts_with(b"# vps-acme-helper:"))
}

fn mail_helper_vhost_body(tenant: &str) -> String {
    format!(
        r#"# vps-acme-helper: HTTP-01 challenge for the mail.<tenant> SAN.
# Mail traffic does NOT pass through nginx — postfix/dovecot bind 25/465/587/993
# directly and serve their own cert via SNI. This vhost only exists so Let's
# Encrypt can validate the mail.<tenant> identifier over HTTP-01.
server {{
    listen 80;
    listen [::]:80;
    server_name mail.{tenant};
    location ^~ /.well-known/acme-challenge/ {{
        root {ACME_WEBROOT};
        default_type "text/plain";
        allow all;
        try_files $uri =404;
    }}
    location / {{ return 404; }}
}}
"#
    )
}

async fn is_key(path: &std::path::Path) -> AgentResult<bool> {
    let args = ["pkey", "-in", &path.to_string_lossy(), "-noout", "-passin", "pass:"];
    match exec::run("openssl", args).await {
        Ok(_) => Ok(true),
        Err(AgentError::Subprocess { code: 1, .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn make_key(path: &std::path::Path) -> AgentResult<()> {
    let tmp = path.with_extension("key.new");
    fs_atomic::remove_if_exists(&tmp).await?;
    let made = async {
        exec::run("openssl", ["genrsa", "-out", &tmp.to_string_lossy(), "2048"]).await?;
        if !is_key(&tmp).await? {
            return Err(AgentError::Other(anyhow::anyhow!(
                "the DKIM key could not be written; is the disk full?"
            )));
        }
        own_by_rspamd(&tmp).await?;
        tokio::fs::rename(&tmp, path).await.map_err(AgentError::Io)
    }
    .await;
    if made.is_err() {
        let _ = fs_atomic::remove_if_exists(&tmp).await;
    }
    made
}

async fn own_by_rspamd(path: &std::path::Path) -> AgentResult<()> {
    fs_atomic::chmod(path, 0o640).await?;
    if let (Some(uid), Some(gid)) = (lookup_uid("_rspamd"), lookup_gid("_rspamd")) {
        let _ = fs_atomic::chown_blocking(path, uid, gid);
    }
    Ok(())
}

async fn key_file(path: &std::path::Path) -> AgentResult<()> {
    if path.exists() {
        if is_key(path).await? {
            return own_by_rspamd(path).await;
        }
        tracing::warn!(path = %path.display(), "the DKIM key file holds no key, making a new one");
        tokio::fs::rename(path, path.with_extension("key.broken"))
            .await
            .map_err(AgentError::Io)?;
    }
    make_key(path).await
}

pub(crate) async fn ensure_dkim_key(domain: &str) -> AgentResult<String> {
    fs_atomic::ensure_dir(std::path::Path::new(DKIM_DIR), 0o750).await?;
    key_file(&PathBuf::from(format!("{DKIM_DIR}/{domain}.{DKIM_SELECTOR}.key"))).await?;
    dns::read_dkim_pubkey(domain).await
}

fn postmaster_target(state: &AppState) -> Option<String> {
    state
        .panel_db
        .with(|c| {
            c.query_row(
                "SELECT email FROM users WHERE role = 'admin' ORDER BY id LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
        })
        .ok()
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| e.contains('@'))
}

fn address_domain(addr: &str) -> &str {
    addr.rsplit_once('@').map(|(_, d)| d).unwrap_or("").trim_end_matches('.')
}

fn target_problem(target: &str, myhostname: Option<&str>, here: Option<bool>) -> Option<String> {
    let domain = address_domain(target);
    let cannot = |why: &str| {
        Some(format!(
            "not made: the admin email {target} cannot receive mail ({why}). \
             Set the first admin's email to an address that receives mail."
        ))
    };
    if !domain.contains('.') || domain.starts_with('.') || domain.contains("..") {
        return cannot("its domain is not a full domain name");
    }
    const LOCAL_TLDS: [&str; 7] =
        ["invalid", "example", "test", "local", "localhost", "localdomain", "internal"];
    const EXAMPLE_DOMAINS: [&str; 3] = ["example.com", "example.org", "example.net"];
    let tld = domain.rsplit('.').next().unwrap_or("");
    if LOCAL_TLDS.contains(&tld) {
        return cannot("its domain is reserved for tests or local networks");
    }
    if EXAMPLE_DOMAINS
        .iter()
        .any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
    {
        return cannot("its domain is reserved for examples");
    }
    match here {
        Some(true) => None,
        Some(false) => cannot(
            format!("{domain} is a mail domain of this server, with no mailbox or forwarder of that name")
                .as_str(),
        ),
        None if myhostname
            .is_some_and(|h| domain.eq_ignore_ascii_case(h.trim().trim_end_matches('.'))) =>
        {
            cannot("it is this server's own mail host name, which takes no mail here")
        }
        None => None,
    }
}

async fn postfix_myhostname() -> Option<String> {
    let name = exec::run("postconf", ["-h", "myhostname"])
        .await
        .ok()
        .map(|out| out.stdout.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|name| !name.is_empty())?;
    let mx = exec::run("dig", ["+short", "+time=3", "+tries=1", "MX", name.as_str()]).await;
    let elsewhere = mx.ok().is_some_and(|out| mx_elsewhere(&out.stdout, &name));
    (!elsewhere).then_some(name)
}

fn mx_elsewhere(dig_short: &str, name: &str) -> bool {
    dig_short
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
        .any(|host| !host.is_empty() && host != name)
}

fn only_forwards_to(destinations: &[String], target: &str) -> bool {
    !destinations.is_empty()
        && destinations.iter().all(|d| d.trim().eq_ignore_ascii_case(target))
}

pub(crate) async fn ensure_postmaster(state: &AppState, domain: &str) -> Option<String> {
    let source = format!("postmaster@{domain}");
    let catch_all = format!("@{domain}");
    let Some(target) = postmaster_target(state) else {
        return Some("the panel has no admin email to forward it to".into());
    };
    if target == source {
        return None;
    }
    let result: AgentResult<Option<String>> = async {
        let mut conn = mail_conn(state).await?;
        let Some(domain_id) = conn
            .exec_first::<u32, _, _>("SELECT id FROM virtual_domains WHERE name = ?", (domain,))
            .await?
        else {
            return Ok(None);
        };
        let mailbox: Option<u32> = conn
            .exec_first("SELECT id FROM virtual_users WHERE email = ?", (&source,))
            .await?;
        let alias: Option<u32> = conn
            .exec_first(
                "SELECT id FROM virtual_aliases WHERE source IN (?, ?) LIMIT 1",
                (&source, &catch_all),
            )
            .await?;
        if mailbox.is_some() || alias.is_some() {
            return Ok(None);
        }
        let target_domain = address_domain(&target);
        let hosted: Option<u32> = conn
            .exec_first("SELECT id FROM virtual_domains WHERE name = ?", (target_domain,))
            .await?;
        let here = match hosted {
            None => None,
            Some(_) => {
                let target_mailbox: Option<u32> = conn
                    .exec_first("SELECT id FROM virtual_users WHERE email = ?", (&target,))
                    .await?;
                let target_alias: Option<u32> = conn
                    .exec_first(
                        "SELECT id FROM virtual_aliases WHERE source IN (?, ?) LIMIT 1",
                        (&target, format!("@{target_domain}")),
                    )
                    .await?;
                Some(target_mailbox.is_some() || target_alias.is_some())
            }
        };
        let myhostname = match here {
            None => postfix_myhostname().await,
            Some(_) => None,
        };
        if let Some(problem) = target_problem(&target, myhostname.as_deref(), here) {
            return Ok(Some(problem));
        }
        conn.exec_drop(
            "INSERT INTO virtual_aliases (domain_id, source, destination) VALUES (?, ?, ?)",
            (domain_id, &source, &target),
        )
        .await?;
        tracing::info!(%source, %target, "postmaster forwarder made");
        Ok(None)
    }
    .await;
    match result {
        Ok(problem) => problem,
        Err(e) => Some(e.to_string()),
    }
}

pub(crate) async fn postmaster_once_admin_address_exists(
    state: &AppState,
    address: &str,
    domain: &str,
) {
    let Some(target) = postmaster_target(state) else {
        return;
    };
    if address != target && address != format!("@{}", address_domain(&target)) {
        return;
    }
    if let Some(problem) = ensure_postmaster(state, domain).await {
        tracing::warn!(%domain, "postmaster forwarder: {problem}");
    }
}

async fn drop_automatic_postmaster(
    state: &AppState,
    conn: &mut mysql_async::Conn,
    email: &str,
) -> AgentResult<()> {
    let Some(target) = postmaster_target(state) else {
        return Ok(());
    };
    let destinations: Vec<String> = conn
        .exec("SELECT destination FROM virtual_aliases WHERE source = ?", (email,))
        .await?;
    if only_forwards_to(&destinations, &target) {
        conn.exec_drop(
            "DELETE FROM virtual_aliases WHERE source = ? AND destination = ?",
            (email, &destinations[0]),
        )
        .await?;
        tracing::info!(%email, %target, "postmaster forwarder removed: the address has a mailbox now");
    }
    Ok(())
}

pub async fn backfill_postmasters(state: AppState) {
    const DONE: &str = "mail.postmaster_backfilled";
    let done = state
        .panel_db
        .with(|c| {
            c.query_row("SELECT value FROM settings WHERE key = ?1", [DONE], |r| r.get::<_, String>(0))
        })
        .is_ok();
    if done {
        return;
    }
    let mut domains: Option<Vec<String>> = None;
    for _ in 0..6 {
        let listed: AgentResult<Vec<String>> = async {
            let mut conn = mail_conn(&state).await?;
            Ok(conn.query("SELECT name FROM virtual_domains ORDER BY name").await?)
        }
        .await;
        if let Ok(names) = listed {
            domains = Some(names);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    }
    let Some(domains) = domains else {
        return;
    };
    for domain in &domains {
        if let Some(problem) = ensure_postmaster(&state, domain).await {
            tracing::warn!(%domain, "postmaster forwarder: {problem}");
            return;
        }
    }
    let _ = state.panel_db.with(|c| {
        c.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'done')",
            [DONE],
        )
    });
}

pub(crate) async fn publish_for_new_zone(state: &AppState, zone: &str) -> Option<String> {
    let mut conn = mail_conn(state).await.ok()?;
    let id: Option<u32> = conn
        .exec_first("SELECT id FROM virtual_domains WHERE name = ?", (zone,))
        .await
        .ok()?;
    id?;
    match ensure_dkim_key(zone).await {
        Ok(pubkey) => publish_mail_records(state, zone, &pubkey)
            .await
            .err()
            .map(|e| format!("mail records for {zone}: {e}")),
        Err(e) => Some(format!("DKIM key for {zone}: {e}")),
    }
}

async fn publish_mail_records(
    state: &AppState,
    domain: &str,
    dkim_pubkey: &str,
) -> AgentResult<Option<Vec<String>>> {
    let mut pconn = state.mariadb.pool().get_conn().await?;
    pconn.query_drop(format!("USE `{PDNS_DB}`")).await?;
    let domain_id: Option<u32> = pconn
        .exec_first("SELECT id FROM domains WHERE name = ?", (domain,))
        .await?;
    let Some(domain_id) = domain_id else {
        return Ok(None);
    };

    let own = dns::own_addrs(state).await;
    let (ipv6_on, stored) = dns::zone_ipv6_on(&mut pconn, domain_id, domain, &own.own_v6).await?;
    let mut report = dns::ReconcileResp::default();
    dns::publish_mail_set(
        &mut pconn,
        domain_id,
        domain,
        Some(dkim_pubkey),
        &own,
        dns::SpfIpv6::of(ipv6_on, stored),
        &mut report,
    )
    .await?;
    let mut notes = report.non_standard_extras;

    let host = format!("mail.{domain}");
    if dns::cname_at(&mut pconn, domain_id, &host).await? {
        notes.push(format!("{host} is a CNAME, so no address was written for it"));
    } else {
        if let Some(ip) = &own.v4 {
            notes.extend(ensure_mail_host_a(&mut pconn, domain_id, &host, ip).await?);
        }
        if ipv6_on || dns::removes_ipv6(stored) {
            dns::mail_host_ipv6(&mut pconn, domain_id, domain, ipv6_on, &own).await?;
        }
    }

    Ok(Some(notes))
}

async fn ensure_mail_host_a(
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    host: &str,
    ip: &str,
) -> AgentResult<Option<String>> {
    let active: Vec<String> = conn
        .exec(
            "SELECT content FROM records WHERE domain_id = ? AND name = ? AND type = 'A' \
             AND content IS NOT NULL AND COALESCE(disabled, 0) = 0",
            (domain_id, host),
        )
        .await?;
    if active.is_empty() {
        dns::insert_record(conn, domain_id, host, "A", ip, 0).await?;
    } else if !active.iter().any(|a| a.trim() == ip) {
        return Ok(Some(format!(
            "The A record of {host} was left as it is: it points at {}, not at this server. \
             To receive mail here, change it to {ip}",
            active.join(", ")
        )));
    }
    Ok(None)
}

#[cfg(unix)]
fn lookup_uid(name: &str) -> Option<u32> {
    nix::unistd::User::from_name(name).ok().flatten().map(|u| u.uid.as_raw())
}

#[cfg(unix)]
fn lookup_gid(name: &str) -> Option<u32> {
    nix::unistd::Group::from_name(name).ok().flatten().map(|g| g.gid.as_raw())
}

#[cfg(not(unix))]
fn lookup_uid(_name: &str) -> Option<u32> { None }
#[cfg(not(unix))]
fn lookup_gid(_name: &str) -> Option<u32> { None }

pub async fn list_mailboxes(State(state): State<AppState>) -> AgentResult<Json<MailboxListResp>> {
    let mut conn = mail_conn(&state).await?;
    let rows: Vec<(u32, String, u64)> = conn
        .query("SELECT id, email, quota_mb FROM virtual_users ORDER BY email")
        .await?;
    let mailboxes = rows
        .into_iter()
        .map(|(id, email, quota_mb)| MailboxRow { id, email, quota_mb })
        .collect();
    Ok(Json(MailboxListResp {
        server: crate::server_ip::panel_host_now(&state.config.panel_host).await,
        mailboxes,
    }))
}

pub(crate) fn mailbox_parts(email: &str) -> AgentResult<(String, String, String)> {
    let email = email.trim().to_lowercase();
    let Some((local, domain)) = email.split_once('@') else {
        return Err(AgentError::Invalid("email must contain @".into()));
    };
    let local_ok = !local.is_empty()
        && local.len() <= 64
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    if !local_ok || !crate::validate::is_safe_subdomain(domain) {
        return Err(AgentError::Invalid("invalid email address".into()));
    }
    let (local, domain) = (local.to_string(), domain.to_string());
    Ok((email, local, domain))
}

pub async fn create_mailbox(
    State(state): State<AppState>,
    Json(req): Json<CreateMailbox>,
) -> AgentResult<Json<CreateMailboxResp>> {
    let (email, local, domain) = mailbox_parts(&req.email)?;
    let password = req.password.unwrap_or_else(random_password);
    let hashed = doveadm_hash(&password).await?;

    let mut conn = mail_conn(&state).await?;
    let domain_id: u32 = conn
        .exec_first("SELECT id FROM virtual_domains WHERE name = ?", (&domain,))
        .await?
        .ok_or_else(|| AgentError::NotFound)?;

    match conn
        .exec_drop(
            "INSERT INTO virtual_users (domain_id, email, password, quota_mb) VALUES (?, ?, ?, ?)",
            (domain_id, &email, &hashed, req.quota_mb),
        )
        .await
    {
        Ok(()) => {}
        Err(mysql_async::Error::Server(mysql_async::ServerError { code: 1062, .. })) => {
            return Err(AgentError::Conflict(format!(
                "{email} already exists. Use Edit to change its password or quota."
            )));
        }
        Err(e) => return Err(e.into()),
    }
    if local == "postmaster" {
        if let Err(e) = drop_automatic_postmaster(&state, &mut conn, &email).await {
            tracing::warn!(%email, error = %e, "automatic postmaster forwarder not removed");
        }
    }
    drop(conn);
    postmaster_once_admin_address_exists(&state, &email, &domain).await;

    Ok(Json(CreateMailboxResp {
        email,
        initial_password: password,
    }))
}

pub async fn update_mailbox(
    State(state): State<AppState>,
    Path(email): Path<String>,
    Json(req): Json<UpdateMailbox>,
) -> AgentResult<Json<OkResponse>> {
    let (email, local, domain) = mailbox_parts(&email)?;
    if req.password.is_none() && req.quota_mb.is_none() {
        return Err(AgentError::Invalid("nothing to change: give a password or a quota_mb".into()));
    }
    if req.password.as_ref().is_some_and(|p| p.chars().count() < MIN_PASSWORD) {
        return Err(AgentError::Invalid(format!(
            "password must be at least {MIN_PASSWORD} characters"
        )));
    }
    let mut conn = mail_conn(&state).await?;
    let known: Option<u32> = conn
        .exec_first("SELECT id FROM virtual_users WHERE email = ?", (&email,))
        .await?;
    if known.is_none() {
        return Err(AgentError::NotFound);
    }
    if let Some(quota_mb) = req.quota_mb {
        let used_mb = maildir_usage(&domain, &local).await?.usage_mb;
        if u64::from(quota_mb) <= used_mb {
            return Err(AgentError::Invalid(format!(
                "quota must be at least {} MB (current usage is {used_mb} MB)",
                used_mb + 1
            )));
        }
    }
    if let Some(password) = req.password {
        let hashed = doveadm_hash(&password).await?;
        conn.exec_drop(
            "UPDATE virtual_users SET password = ? WHERE email = ?",
            (hashed, &email),
        )
        .await?;
    }
    if let Some(quota_mb) = req.quota_mb {
        conn.exec_drop(
            "UPDATE virtual_users SET quota_mb = ? WHERE email = ?",
            (quota_mb, &email),
        )
        .await?;
    }
    Ok(Json(OkResponse::default()))
}

pub async fn mailbox_usage(
    Path(email): Path<String>,
) -> AgentResult<Json<MailboxUsageResp>> {
    let (_email, local, domain) = mailbox_parts(&email)?;
    maildir_usage(&domain, &local).await.map(Json)
}

async fn maildir_usage(domain: &str, local: &str) -> AgentResult<MailboxUsageResp> {
    let path = format!("/var/vmail/{domain}/{local}");
    if !std::path::Path::new(&path).exists() {
        return Ok(MailboxUsageResp {
            usage_bytes: 0,
            usage_mb: 0,
        });
    }
    let output = exec::run("du", ["-sb", path.as_str()]).await?;
    let usage_bytes: u64 = output
        .stdout
        .split_whitespace()
        .next()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let usage_mb = (usage_bytes + 1_048_575) / 1_048_576;
    Ok(MailboxUsageResp {
        usage_bytes,
        usage_mb,
    })
}

#[derive(Serialize)]
pub struct DeleteMailboxResp {
    pub ok: bool,
    pub maildir_trash_id: Option<String>,
    pub forwarders_removed: u64,
}

async fn remove_forwarders_of(state: &AppState, email: &str) -> AgentResult<u64> {
    let removed: Result<u64, mysql_async::Error> = async {
        let mut conn = state.mariadb.pool().get_conn().await?;
        conn.query_drop(format!("USE `{MAIL_DB}`")).await?;
        conn.exec_drop(
            "DELETE FROM virtual_aliases WHERE source = ? OR destination = ?",
            (email, email),
        )
        .await?;
        Ok(conn.affected_rows())
    }
    .await;
    removed.map_err(|e| {
        AgentError::Other(anyhow::anyhow!(
            "The mailbox {email} was deleted, but its forwarders could not be removed: {e}.              Remove the forwarders that name {email} under Forwarders on the Mailboxes page."
        ))
    })
}

pub async fn delete_mailbox(
    State(state): State<AppState>,
    Path(email): Path<String>,
) -> AgentResult<Json<DeleteMailboxResp>> {
    const DELETE_ROW: &str = "DELETE FROM virtual_users WHERE email = ?";
    let mut conn = mail_conn(&state).await?;
    let parts = mailbox_parts(&email);
    let row_email = parts.as_ref().map(|(e, _, _)| e.clone()).unwrap_or_else(|_| email.clone());

    let Ok((_, local, domain)) = parts else {
        conn.exec_drop(DELETE_ROW, (&row_email,)).await?;
        tracing::warn!(email = %email, "mailbox deleted; address not path-safe, maildir left alone");
        let forwarders_removed = remove_forwarders_of(&state, &row_email).await?;
        return Ok(Json(DeleteMailboxResp { ok: true, maildir_trash_id: None, forwarders_removed }));
    };
    let maildir = PathBuf::from(format!("/var/vmail/{domain}/{local}"));
    if !is_real_dir(&maildir).await {
        conn.exec_drop(DELETE_ROW, (&row_email,)).await?;
        let forwarders_removed = remove_forwarders_of(&state, &row_email).await?;
        return Ok(Json(DeleteMailboxResp { ok: true, maildir_trash_id: None, forwarders_removed }));
    }

    let trash_id = crate::handlers::files::trash_system_path(&maildir)
        .await
        .map_err(|e| mail_not_trashed(&row_email, &maildir, e))?;
    let mut deleted = conn.exec_drop(DELETE_ROW, (&row_email,)).await;
    if deleted.is_err() {
        if let Ok(mut fresh) = mail_conn(&state).await {
            deleted = fresh.exec_drop(DELETE_ROW, (&row_email,)).await;
        }
    }
    if let Err(e) = deleted {
        return Err(AgentError::Other(anyhow::anyhow!(
            "The mail of {row_email} is in the trash now (Files > Trash, entry {trash_id}), but the mailbox itself could not be deleted: {e}. \
             It still exists and can still log in, without its mail. Delete it again to finish, or restore its mail from Files > Trash."
        )));
    }
    if is_real_dir(&maildir).await {
        match crate::handlers::files::trash_system_path(&maildir).await {
            Ok(id) => tracing::info!(email = %row_email, trash_id = %id, "mail delivered while the mailbox was being deleted moved to trash"),
            Err(e) => tracing::warn!(email = %row_email, error = %e, "mail delivered while the mailbox was being deleted is still at {}", maildir.display()),
        }
    }
    tracing::info!(email = %row_email, trash_id = %trash_id, "mailbox deleted; maildir moved to trash");
    let forwarders_removed = remove_forwarders_of(&state, &row_email).await?;
    Ok(Json(DeleteMailboxResp {
        ok: true,
        maildir_trash_id: Some(trash_id),
        forwarders_removed,
    }))
}

async fn is_real_dir(path: &std::path::Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .map(|m| m.file_type().is_dir())
        .unwrap_or(false)
}

fn mail_not_trashed(email: &str, maildir: &std::path::Path, e: AgentError) -> AgentError {
    match e {
        AgentError::Conflict(why) => {
            let why = why.trim();
            let stop = if why.ends_with(['.', '!', '?']) { "" } else { "." };
            AgentError::Conflict(format!("{why}{stop} The mailbox {email} was not deleted."))
        }
        e => AgentError::Other(anyhow::anyhow!(
            "The mail of {email} at {} could not be moved to the trash, so the mailbox was not deleted: {e}",
            maildir.display()
        )),
    }
}

async fn doveadm_hash(password: &str) -> AgentResult<String> {
    let password = password.to_string();
    tokio::task::spawn_blocking(move || {
        let params = sha_crypt::Sha512Params::new(5000)
            .map_err(|e| AgentError::Other(anyhow::anyhow!("sha512 params: {e:?}")))?;
        let hash = sha_crypt::sha512_simple(&password, &params)
            .map_err(|e| AgentError::Other(anyhow::anyhow!("sha512 hash: {e:?}")))?;
        Ok(format!("{{SHA512-CRYPT}}{hash}"))
    })
    .await
    .map_err(|e| AgentError::Other(anyhow::anyhow!("join error: {e}")))?
}

fn random_password() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 18];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::{
        address_domain, is_key, is_mail_helper_vhost, key_file, mail_helper_vhost_body, mail_not_trashed,
        mailbox_parts, mx_elsewhere, only_forwards_to, target_problem,
    };
    use crate::error::AgentError;

    const MAILHOST: Option<&str> = Some("vps-1.provider.example.co");

    #[tokio::test]
    async fn a_dkim_key_file_without_a_key_is_made_again_and_a_good_one_is_kept() {
        let dir = std::env::temp_dir().join(format!("vps-panel-dkim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("example.com.default.key");
        std::fs::write(&path, "").unwrap();
        assert!(!is_key(&path).await.unwrap());
        key_file(&path).await.unwrap();
        assert!(is_key(&path).await.unwrap());
        let made = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        key_file(&path).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), made);
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o640);
        assert!(!dir.join("example.com.default.key.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn postmaster_is_forwarded_only_to_an_address_that_receives_mail() {
        assert_eq!(target_problem("ops@example.co.uk", MAILHOST, None), None);
        assert_eq!(target_problem("ops@example.co.uk", None, None), None);
        assert_eq!(target_problem("ops@hosted.example.co", MAILHOST, Some(true)), None);
        for target in [
            "admin@localhost",
            "admin@vps-panel.local",
            "admin@server.localdomain",
            "admin@box.internal",
            "admin@x.invalid",
            "admin@site.example",
            "admin@site.test",
            "admin@example.com",
            "admin@mail.example.org",
            "admin@example.net.",
            "admin@.co",
            "admin@a..co",
        ] {
            let problem = target_problem(target, MAILHOST, None);
            let msg = problem.unwrap_or_else(|| panic!("{target} should be refused"));
            assert!(msg.contains(target), "{msg}");
            assert!(msg.contains("Set the first admin's email"), "{msg}");
        }
        assert_eq!(target_problem("ops@myexample.com", MAILHOST, None), None);
    }

    #[test]
    fn an_mx_of_another_name_takes_the_host_names_mail_elsewhere() {
        assert!(mx_elsewhere("1 aspmx.l.google.example.\n5 alt1.aspmx.l.google.example.\n", "panel.example.co"));
        assert!(!mx_elsewhere("10 panel.example.co.\n", "panel.example.co"));
        assert!(!mx_elsewhere("", "panel.example.co"));
    }

    #[test]
    fn postfix_own_host_name_takes_mail_only_as_a_mail_domain_of_its_own() {
        let problem = target_problem("admin@vps-1.provider.example.co", MAILHOST, None).unwrap();
        assert!(problem.contains("own mail host name"), "{problem}");
        assert!(
            target_problem("admin@vps-1.provider.example.co", Some(" VPS-1.Provider.example.co. "), None)
                .is_some()
        );
        assert_eq!(target_problem("admin@vps-1.provider.example.co", MAILHOST, Some(true)), None);
        let problem =
            target_problem("admin@vps-1.provider.example.co", MAILHOST, Some(false)).unwrap();
        assert!(problem.contains("no mailbox or forwarder"), "{problem}");
        assert_eq!(target_problem("me@panel.example.co", MAILHOST, None), None);
        assert_eq!(target_problem("admin@vps-1.provider.example.co", None, None), None);
    }

    #[test]
    fn a_hosted_domain_without_that_address_is_refused() {
        let problem = target_problem("ops@hosted.example.co", MAILHOST, Some(false)).unwrap();
        assert!(problem.contains("hosted.example.co is a mail domain of this server"), "{problem}");
    }

    #[test]
    fn address_domain_takes_the_part_after_the_last_at() {
        assert_eq!(address_domain("ops@example.co"), "example.co");
        assert_eq!(address_domain("ops@example.co."), "example.co");
        assert_eq!(address_domain("no-at"), "");
    }

    #[test]
    fn only_the_untouched_automatic_forwarder_is_recognised() {
        let admin = "ops@example.co";
        assert!(only_forwards_to(&["ops@example.co".into()], admin));
        assert!(only_forwards_to(&["ops@example.co".into(), "OPS@example.co".into()], admin));
        assert!(!only_forwards_to(&[], admin));
        assert!(!only_forwards_to(&["someone@example.co".into()], admin));
        assert!(!only_forwards_to(&["ops@example.co".into(), "dmarc@example.co".into()], admin));
    }

    #[test]
    fn a_maildir_the_trash_did_not_take_leaves_the_mailbox_and_says_so() {
        let maildir = std::path::Path::new("/var/vmail/example.com/jane");
        let refused = AgentError::Conflict(
            "jane is 12 GB and the disk the trash is on has 3 GB free".into(),
        );
        match mail_not_trashed("jane@example.com", maildir, refused) {
            AgentError::Conflict(msg) => assert_eq!(
                msg,
                "jane is 12 GB and the disk the trash is on has 3 GB free. The mailbox jane@example.com was not deleted."
            ),
            other => panic!("expected a conflict, got {other}"),
        }
        match mail_not_trashed("jane@example.com", maildir, AgentError::Conflict("No room. ".into())) {
            AgentError::Conflict(msg) => {
                assert_eq!(msg, "No room. The mailbox jane@example.com was not deleted.")
            }
            other => panic!("expected a conflict, got {other}"),
        }
        let failed = AgentError::Io(std::io::Error::other("No space left on device"));
        let msg = mail_not_trashed("jane@example.com", maildir, failed).to_string();
        assert!(msg.contains("/var/vmail/example.com/jane could not be moved to the trash"), "{msg}");
        assert!(msg.contains("so the mailbox was not deleted"), "{msg}");
        assert!(msg.contains("No space left on device"), "{msg}");
    }

    #[test]
    fn only_the_acme_helper_is_recognised_as_the_helper() {
        assert!(is_mail_helper_vhost(Some(mail_helper_vhost_body("example.com").as_bytes())));
        assert!(!is_mail_helper_vhost(Some(b"# vps-app:webmail\nserver {\n}\n")));
        assert!(!is_mail_helper_vhost(Some(b"server {\n    server_name mail.example.com;\n}\n")));
        assert!(!is_mail_helper_vhost(None));
    }

    #[test]
    fn mailbox_parts_lowercases_real_addresses() {
        let (email, local, domain) = mailbox_parts(" Jane.Doe@59example.com ").unwrap();
        assert_eq!(email, "jane.doe@59example.com");
        assert_eq!(local, "jane.doe");
        assert_eq!(domain, "59example.com");
        assert!(mailbox_parts("info+news@example.org").is_ok());
        assert!(mailbox_parts("customer_support-2@mail.example.co.uk").is_ok());
    }

    #[test]
    fn mailbox_parts_refuses_anything_path_like() {
        for bad in [
            "../x@a.com", "a/b@a.com", "..@a.com", ".a@a.com", "a.@a.com", "a..b@a.com",
            "a@../etc", "a@a.com/..", "a@b", "noat", "@a.com", "a@", "a b@a.com",
        ] {
            assert!(mailbox_parts(bad).is_err(), "{bad} should be refused");
        }
    }
}
