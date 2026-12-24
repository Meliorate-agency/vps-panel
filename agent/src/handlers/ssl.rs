use crate::config::Config;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::ipc::{tasks::TaskHandle, TaskAccepted};
use crate::state::AppState;
use axum::{extract::State, Json};
use mysql_async::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Deserialize)]
pub struct IssueReq {
    pub domain: String,
}

#[derive(Serialize)]
pub struct CertRow {
    pub domain: String,
    pub not_after: String,
    pub days_remaining: i64,
    pub serving: bool,
}

pub(crate) fn resolve_acme_email(panel_db: &crate::db::PanelDb, cfg: &Config) -> String {
    let from_db = panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'panel.acme_email'",
                [],
                |row| row.get::<_, String>(0),
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(String::new()),
                other => Err(other),
            })
        })
        .ok();
    match from_db {
        Some(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => cfg.acme_email.clone(),
    }
}

pub async fn list(State(state): State<AppState>) -> AgentResult<Json<Vec<CertRow>>> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for dir in ["/etc/vps-panel/certs", "/etc/letsencrypt/live"] {
        read_certs_dir(&state, std::path::Path::new(dir), &mut rows, &mut seen).await;
    }
    rows.sort_by(|a, b| a.domain.cmp(&b.domain));
    Ok(Json(rows))
}

async fn read_certs_dir(
    state: &AppState,
    dir: &std::path::Path,
    rows: &mut Vec<CertRow>,
    seen: &mut std::collections::HashSet<String>,
) {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(e) => e,
        Err(_) => return,
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let path = entry.path().join("fullchain.pem");
        if !path.exists() {
            continue;
        }
        let domain = entry.file_name().to_string_lossy().into_owned();
        if !seen.insert(domain.clone()) {
            continue;
        }
        let (not_after, days_remaining) = cert_expiry(&path).await.unwrap_or_default();
        let serving = has_serving_vhost(state, &domain).await
            || !mail_tenants_covered(state, &path).await.is_empty()
            || is_default_mail_cert(&domain).await;
        rows.push(CertRow {
            domain,
            not_after,
            days_remaining,
            serving,
        });
    }
}

pub async fn issue(
    State(state): State<AppState>,
    Json(req): Json<IssueReq>,
) -> AgentResult<Json<TaskAccepted>> {
    spawn_issue_task(&state, "ssl.issue", req.domain)
}

pub async fn renew(
    State(state): State<AppState>,
    Json(req): Json<IssueReq>,
) -> AgentResult<Json<TaskAccepted>> {
    spawn_issue_task(&state, "ssl.renew", req.domain)
}

fn spawn_issue_task(state: &AppState, kind: &str, domain: String) -> AgentResult<Json<TaskAccepted>> {
    let domain = domain.trim().trim_end_matches('.').to_lowercase();
    if !crate::validate::is_safe_subdomain(&domain) {
        return Err(AgentError::Invalid("invalid domain".into()));
    }
    let task = state.tasks.create(&format!("{kind}:{domain}"));
    let task_id = task.id.clone();
    let state_clone = state.clone();
    let cfg = state.config.clone();
    let panel_db = state.panel_db.clone();
    tokio::spawn(async move {
        task.start();
        let acme_email = resolve_acme_email(&panel_db, &cfg);
        let names = desired_san_set(&state_clone, &domain).await;
        let renewal = tokio::fs::try_exists(format!("/etc/vps-panel/certs/{domain}/fullchain.pem"))
            .await
            .unwrap_or(false);
        let failed = acme_preflight_failures(&state_clone, &names, &task).await;
        if failed.iter().any(|(name, _)| !renewal || *name == domain) {
            log_preflight_failures(&preflight_lines(&failed), &task);
            task.finish(false);
            return;
        }
        if !failed.is_empty() {
            task.log(
                "renewing all the same: a name that cannot be validated is left out of the certificate",
            );
        }
        let ordered = if renewal {
            renew_for_names(&state_clone, &cfg, &acme_email, &domain, &names, &task)
                .await
                .map(|_| ())
        } else {
            issue_for_names(&cfg, &acme_email, &domain, &names, &task).await
        };
        match ordered {
            Ok(()) => {
                if let Err(e) = regenerate_mail_sni(&state_clone).await {
                    task.log(format!("mail sni regen warning: {e}"));
                }
                match reload_nginx_checked().await {
                    Ok(()) => {
                        task.log("nginx reloaded; the new certificate is live");
                        task.finish(true);
                    }
                    Err(e) => {
                        task.log(format!("certificate saved, but {e}"));
                        task.finish(false);
                    }
                }
            }
            Err(e) => {
                task.log(format!("error: {e}"));
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

const NGINX_RELOAD_DUE: &str = "/etc/vps-panel/nginx-reload-due";

pub(crate) async fn reload_nginx_checked() -> Result<(), String> {
    let due = std::path::Path::new(NGINX_RELOAD_DUE);
    if let Err(e) = fs_atomic::write(due, b"", 0o600).await {
        tracing::warn!(error = %e, "could not note that nginx has a certificate to load");
    }
    if let Err(e) = crate::handlers::nginx::test_config().await {
        return Err(format!("nginx -t failed, so nginx was not reloaded: {e}"));
    }
    exec::run("systemctl", ["reload", "nginx"])
        .await
        .map_err(|e| format!("nginx reload failed: {e}"))?;
    let _ = fs_atomic::remove_if_exists(due).await;
    Ok(())
}

async fn reload_nginx_if_due() {
    if !tokio::fs::try_exists(NGINX_RELOAD_DUE).await.unwrap_or(false) {
        return;
    }
    match reload_nginx_checked().await {
        Ok(()) => tracing::info!("nginx loaded a certificate that was saved earlier"),
        Err(e) => tracing::warn!(error = %e, "nginx still has a saved certificate to load"),
    }
}

pub(crate) async fn ensure_mail_acme_helpers(state: &AppState, names: &[String], task: &TaskHandle) {
    for name in names {
        let Some(tenant) = name.strip_prefix("mail.") else {
            continue;
        };
        if !has_mail_domain(state, tenant).await {
            continue;
        }
        if let Err(e) = crate::handlers::mail::ensure_mail_http_vhost(tenant).await {
            task.log(format!("could not install the ACME helper vhost for {name}: {e}"));
        }
    }
}

async fn run_acme_preflight(state: &AppState, names: &[String], task: &TaskHandle) -> bool {
    let failed = acme_preflight_failures(state, names, task).await;
    log_preflight_failures(&preflight_lines(&failed), task);
    failed.is_empty()
}

async fn acme_preflight_failures(
    state: &AppState,
    names: &[String],
    task: &TaskHandle,
) -> Vec<(String, String)> {
    ensure_mail_acme_helpers(state, names, task).await;
    let mut failed = Vec::new();
    for name in names {
        if let Err(e) = crate::handlers::dns::preflight_acme_dns(state, name, task).await {
            task.log(format!("ssl preflight failed for {name}: {e}"));
            failed.push((name.clone(), e));
        }
    }
    failed
}

fn preflight_lines(failed: &[(String, String)]) -> Vec<String> {
    failed.iter().map(|(name, why)| format!("{name}: {why}")).collect()
}

pub(crate) fn log_preflight_failures(failed: &[String], task: &TaskHandle) {
    if !failed.is_empty() {
        task.log(format!(
            "no certificate was ordered, DNS is not ready: {}",
            failed.join(" | ")
        ));
    }
}

pub async fn issue_for(
    cfg: &Config,
    acme_email: &str,
    domain: &str,
    task: &TaskHandle,
) -> AgentResult<()> {
    issue_for_names(cfg, acme_email, domain, &[domain.to_string()], task).await
}

pub async fn issue_for_names(
    cfg: &Config,
    acme_email: &str,
    primary: &str,
    names: &[String],
    task: &TaskHandle,
) -> AgentResult<()> {
    order_and_install(cfg, acme_email, primary, names, task)
        .await
        .map_err(AgentError::from)
}

enum OrderError {
    Invalid {
        unvalidated: Vec<String>,
        detail: String,
    },
    Other(AgentError),
}

impl From<AgentError> for OrderError {
    fn from(e: AgentError) -> Self {
        OrderError::Other(e)
    }
}

impl From<OrderError> for AgentError {
    fn from(e: OrderError) -> Self {
        match e {
            OrderError::Invalid { detail, .. } => {
                AgentError::Other(anyhow::anyhow!("order invalid: {detail}"))
            }
            OrderError::Other(e) => e,
        }
    }
}

pub(crate) async fn renew_for_names(
    state: &AppState,
    cfg: &Config,
    acme_email: &str,
    primary: &str,
    names: &[String],
    task: &TaskHandle,
) -> AgentResult<Vec<String>> {
    let (unvalidated, detail) = match order_and_install(cfg, acme_email, primary, names, task).await {
        Ok(()) => return Ok(names.to_vec()),
        Err(OrderError::Invalid { unvalidated, detail }) => (unvalidated, detail),
        Err(OrderError::Other(e)) => return Err(e),
    };
    let failed = || AgentError::Other(anyhow::anyhow!("order invalid: {detail}"));
    let mut not_here = Vec::new();
    for name in renewal_suspects(primary, names, &unvalidated) {
        if let Err(why) = crate::handlers::dns::verify_public_dns(state, &name).await {
            not_here.push((name, why));
        }
    }
    let left_out: Vec<String> = not_here.iter().map(|(name, _)| name.clone()).collect();
    let Some(kept) = renewal_retry_names(primary, names, &left_out) else {
        return Err(failed());
    };
    if let Err(why) = crate::handlers::dns::verify_public_dns(state, primary).await {
        task.log(format!(
            "not ordering again without {}: the DNS check does not find {primary} here either ({why})",
            left_out.join(", ")
        ));
        return Err(failed());
    }
    for (name, why) in &not_here {
        task.log(format!("leaving {name} out of the certificate: {why}"));
        tracing::warn!(cert = %primary, %name, reason = %why, "renewal: name left out of the certificate");
    }
    task.log(format!("ordering once more for {}", kept.join(", ")));
    issue_for_names(cfg, acme_email, primary, &kept, task).await?;
    task.log(format!(
        "renewed without {}. Renew the certificate again once DNS for {} points at this server",
        left_out.join(", "),
        if left_out.len() == 1 { "that name" } else { "those names" }
    ));
    Ok(kept)
}

fn renewal_suspects(primary: &str, names: &[String], unvalidated: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| {
            !n.eq_ignore_ascii_case(primary)
                && unvalidated.iter().any(|u| u.eq_ignore_ascii_case(n))
        })
        .cloned()
        .collect()
}

fn renewal_retry_names(primary: &str, names: &[String], left_out: &[String]) -> Option<Vec<String>> {
    let kept: Vec<String> = names
        .iter()
        .filter(|n| n.as_str() == primary || !left_out.contains(n))
        .cloned()
        .collect();
    (kept.len() < names.len()).then_some(kept)
}

async fn order_and_install(
    cfg: &Config,
    acme_email: &str,
    primary: &str,
    names: &[String],
    task: &TaskHandle,
) -> Result<(), OrderError> {
    if names.is_empty() {
        return Err(AgentError::Invalid("no domain names supplied".into()).into());
    }

    if let Err(e) = crate::validate::validate_acme_email(acme_email) {
        task.log(format!("{e}"));
        return Err(e.into());
    }

    let lock = cert_order_lock(primary);
    let _order_guard = lock.lock().await;

    let (cert_pem, key_pem) =
        match tokio::time::timeout(ORDER_TIMEOUT, order_certificate(cfg, acme_email, names, task)).await {
            Ok(ordered) => ordered?,
            Err(_) => {
                return Err(AgentError::Other(anyhow::anyhow!(
                    "the ACME server did not complete the order within {} minutes",
                    ORDER_TIMEOUT.as_secs() / 60
                ))
                .into())
            }
        };

    let cert_dir = PathBuf::from(format!("/etc/vps-panel/certs/{primary}"));
    let cert_file = cert_dir.join("fullchain.pem");
    let key_file = cert_dir.join("privkey.pem");
    fs_atomic::ensure_dir(&cert_dir, 0o750).await?;
    let previous_cert = tokio::fs::read(&cert_file).await.ok();
    fs_atomic::write(&cert_file, cert_pem.as_bytes(), 0o640).await?;
    if let Err(e) = fs_atomic::write(&key_file, key_pem.as_bytes(), 0o640).await {
        let _ = match previous_cert {
            Some(old) => fs_atomic::write(&cert_file, &old, 0o640).await,
            None => fs_atomic::remove_if_exists(&cert_file).await,
        };
        return Err(e.into());
    }
    if cfg.vps_panel_gid != 0 {
        let _ = fs_atomic::chown_blocking(&cert_file, 0, cfg.vps_panel_gid);
        let _ = fs_atomic::chown_blocking(&key_file, 0, cfg.vps_panel_gid);
    }

    task.log(format!("certificate written to {}", cert_dir.display()));

    if primary == live_panel_host(cfg).await || is_default_mail_cert(primary).await {
        task.log("rewiring postfix and dovecot to use the new certificate");
        if let Err(e) = apply_mail_cert(primary, &cert_dir).await {
            task.log(format!("mail tls update failed: {e}"));
        }
    }

    Ok(())
}

const ORDER_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_LIMIT: Duration = Duration::from_secs(180);

struct TokenFiles(Vec<PathBuf>);

impl Drop for TokenFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn order_certificate(
    cfg: &Config,
    acme_email: &str,
    names: &[String],
    task: &TaskHandle,
) -> Result<(String, String), OrderError> {
    use instant_acme::{
        Account, AuthorizationStatus, ChallengeType, Identifier, NewAccount, NewOrder, OrderStatus,
    };

    let account = match load_acme_account(&cfg.acme_directory, acme_email).await {
        Some(account) => {
            task.log(format!("using the saved ACME account at {}", cfg.acme_directory));
            account
        }
        None => {
            task.log(format!("creating ACME account at {}", cfg.acme_directory));
            let (account, credentials) = Account::create(
                &NewAccount {
                    contact: &[&format!("mailto:{}", acme_email)],
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                &cfg.acme_directory,
                None,
            )
            .await
            .map_err(|e| AgentError::Other(anyhow::anyhow!("acme account: {e}")))?;
            save_acme_account(&cfg.acme_directory, acme_email, credentials).await;
            account
        }
    };

    task.log(format!("ordering certificate for {}", names.join(", ")));
    let identifiers: Vec<Identifier> =
        names.iter().map(|n| Identifier::Dns(n.clone())).collect();
    let mut order = account
        .new_order(&NewOrder {
            identifiers: &identifiers,
        })
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("acme new_order: {e}")))?;

    let authorizations = order
        .authorizations()
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("acme authorizations: {e}")))?;

    let mut token_files = TokenFiles(Vec::new());
    for auth in &authorizations {
        match auth.status {
            AuthorizationStatus::Pending => {}
            AuthorizationStatus::Valid => continue,
            other => {
                return Err(AgentError::Other(anyhow::anyhow!(
                    "unexpected authorization status: {other:?}"
                ))
                .into())
            }
        }
        let challenge = auth
            .challenges
            .iter()
            .find(|c| c.r#type == ChallengeType::Http01)
            .ok_or_else(|| AgentError::Other(anyhow::anyhow!("no http-01 challenge offered")))?;

        let key_auth = order.key_authorization(challenge);
        let token_path = PathBuf::from(format!(
            "{}/.well-known/acme-challenge/{}",
            crate::nginx_template::ACME_WEBROOT,
            challenge.token
        ));
        task.log(format!("placing challenge token at {}", token_path.display()));
        fs_atomic::ensure_dir(token_path.parent().unwrap(), 0o755).await?;
        fs_atomic::write(&token_path, key_auth.as_str().as_bytes(), 0o644).await?;
        token_files.0.push(token_path);

        order
            .set_challenge_ready(&challenge.url)
            .await
            .map_err(|e| AgentError::Other(anyhow::anyhow!("set_challenge_ready: {e}")))?;
    }

    task.log("polling order status");
    let deadline = tokio::time::Instant::now() + POLL_LIMIT;
    let mut delay = Duration::from_secs(2);
    loop {
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(10));
        let state = order
            .refresh()
            .await
            .map_err(|e| AgentError::Other(anyhow::anyhow!("order refresh: {e}")))?;
        match state.status {
            OrderStatus::Ready => break,
            OrderStatus::Invalid => {
                let (detail, unvalidated) = match order.authorizations().await {
                    Ok(auths) => (format_invalid_order(&auths), unvalidated_names(&auths)),
                    Err(e) => (
                        format!("(could not fetch authorizations: {e})"),
                        names.to_vec(),
                    ),
                };
                task.log(format!("order invalid: {detail}"));
                return Err(OrderError::Invalid { unvalidated, detail });
            }
            _ if tokio::time::Instant::now() >= deadline => {
                let detail = match order.authorizations().await {
                    Ok(auths) => format_stuck_order(&auths),
                    Err(e) => format!("could not fetch authorizations: {e}"),
                };
                task.log(format!("order still pending: {detail}"));
                return Err(AgentError::Other(anyhow::anyhow!(
                    "order did not become ready within {} s: {detail}",
                    POLL_LIMIT.as_secs()
                ))
                .into());
            }
            _ => continue,
        }
    }
    drop(token_files);

    let mut params = rcgen::CertificateParams::new(names.to_vec())
        .map_err(|e| AgentError::Other(anyhow::anyhow!("rcgen params: {e}")))?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    let key_pair = rcgen::KeyPair::generate()
        .map_err(|e| AgentError::Other(anyhow::anyhow!("rcgen keypair: {e}")))?;
    let csr = params
        .serialize_request(&key_pair)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("rcgen csr: {e}")))?;
    let csr_der = csr.der();

    task.log("finalizing order");
    order
        .finalize(csr_der)
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("finalize: {e}")))?;

    let cert_pem = loop {
        match order
            .certificate()
            .await
            .map_err(|e| AgentError::Other(anyhow::anyhow!("certificate: {e}")))?
        {
            Some(c) => break c,
            None => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    };

    Ok((cert_pem, key_pair.serialize_pem()))
}

async fn live_panel_host(cfg: &Config) -> String {
    let live = crate::handlers::system::current_panel_host().await;
    if live.is_empty() {
        cfg.panel_host.to_lowercase()
    } else {
        live
    }
}

const ACME_ACCOUNT_FILE: &str = "/etc/vps-panel/acme-account.json";

#[derive(Serialize, Deserialize)]
struct SavedAcmeAccount {
    directory: String,
    email: String,
    credentials: instant_acme::AccountCredentials,
}

async fn load_acme_account(directory: &str, email: &str) -> Option<instant_acme::Account> {
    let body = tokio::fs::read(ACME_ACCOUNT_FILE).await.ok()?;
    let saved: SavedAcmeAccount = serde_json::from_slice(&body).ok()?;
    if saved.directory != directory || saved.email != email {
        return None;
    }
    match instant_acme::Account::from_credentials(saved.credentials).await {
        Ok(account) => Some(account),
        Err(e) => {
            tracing::warn!(error = %e, "saved ACME account could not be loaded; creating a new one");
            None
        }
    }
}

async fn save_acme_account(directory: &str, email: &str, credentials: instant_acme::AccountCredentials) {
    let saved = SavedAcmeAccount {
        directory: directory.to_string(),
        email: email.to_string(),
        credentials,
    };
    match serde_json::to_vec(&saved) {
        Ok(body) => {
            if let Err(e) = fs_atomic::write(std::path::Path::new(ACME_ACCOUNT_FILE), &body, 0o600).await {
                tracing::warn!(error = %e, "could not save the ACME account");
            }
        }
        Err(e) => tracing::warn!(error = %e, "could not serialize the ACME account"),
    }
}

fn cert_order_lock(primary: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .entry(primary.to_string())
        .or_default()
        .clone()
}

fn unvalidated_names(auths: &[instant_acme::Authorization]) -> Vec<String> {
    use instant_acme::{AuthorizationStatus, Identifier};
    auths
        .iter()
        .filter(|auth| auth.status != AuthorizationStatus::Valid)
        .map(|auth| match &auth.identifier {
            Identifier::Dns(d) => d.to_ascii_lowercase(),
        })
        .collect()
}

fn format_stuck_order(auths: &[instant_acme::Authorization]) -> String {
    use instant_acme::{AuthorizationStatus, Identifier};
    let parts: Vec<String> = auths
        .iter()
        .filter(|auth| auth.status != AuthorizationStatus::Valid)
        .map(|auth| {
            let Identifier::Dns(id) = &auth.identifier;
            let challenges: Vec<String> = auth
                .challenges
                .iter()
                .filter(|c| c.r#type == instant_acme::ChallengeType::Http01)
                .map(|c| format!("http-01 {:?}", c.status).to_lowercase())
                .collect();
            if challenges.is_empty() {
                format!("{id} {:?}", auth.status).to_lowercase()
            } else {
                format!("{id} {}", challenges.join(", "))
            }
        })
        .collect();
    if parts.is_empty() {
        "every name validated, waiting on the CA".to_string()
    } else {
        format!(
            "{}. The CA was still trying to fetch the challenge over http on port 80, which usually means port 80 for that name does not reach this server: check its A and AAAA records and any firewall in front of the server",
            parts.join("; ")
        )
    }
}

fn format_invalid_order(auths: &[instant_acme::Authorization]) -> String {
    use instant_acme::{AuthorizationStatus, Identifier};
    let mut parts = Vec::new();
    for auth in auths {
        let id = match &auth.identifier {
            Identifier::Dns(d) => d.as_str(),
        };
        if auth.status == AuthorizationStatus::Valid {
            continue;
        }
        let mut errs = Vec::new();
        for ch in &auth.challenges {
            if let Some(err) = &ch.error {
                let typ = err.r#type.as_deref().unwrap_or("?");
                let det = err.detail.as_deref().unwrap_or("(no detail)");
                errs.push(format!("{:?}={typ} {det}", ch.r#type));
            }
        }
        if errs.is_empty() {
            parts.push(format!("{id} status={:?}", auth.status));
        } else {
            parts.push(format!("{id}: {}", errs.join(", ")));
        }
    }
    if parts.is_empty() {
        "(no challenge errors reported)".to_string()
    } else {
        parts.join(" | ")
    }
}

const DOVECOT_TLS_CONF: &str = "/etc/dovecot/conf.d/98-vps-panel-tls.conf";

fn names_cert_of(postfix: &str, dovecot: &str, domain: &str) -> bool {
    let ours = format!("/etc/vps-panel/certs/{domain}/fullchain.pem");
    postfix.trim() == ours
        || dovecot
            .lines()
            .filter_map(|l| l.trim().strip_prefix("ssl_cert"))
            .filter_map(|l| l.trim_start().strip_prefix('='))
            .any(|v| v.trim().trim_start_matches('<').trim() == ours)
}

async fn is_default_mail_cert(domain: &str) -> bool {
    let postfix = exec::run("postconf", ["-h", "smtpd_tls_cert_file"])
        .await
        .map(|out| out.stdout)
        .unwrap_or_default();
    let dovecot = tokio::fs::read_to_string(DOVECOT_TLS_CONF).await.unwrap_or_default();
    names_cert_of(&postfix, &dovecot, domain)
}

pub(crate) async fn apply_mail_cert(domain: &str, cert_dir: &std::path::Path) -> AgentResult<()> {
    let cert = cert_dir.join("fullchain.pem");
    let key = cert_dir.join("privkey.pem");
    let cert_str = cert.to_str().unwrap_or("");
    let key_str = key.to_str().unwrap_or("");

    exec::run(
        "postconf",
        ["-e", &format!("smtpd_tls_cert_file={cert_str}")],
    )
    .await?;
    exec::run(
        "postconf",
        ["-e", &format!("smtpd_tls_key_file={key_str}")],
    )
    .await?;

    let dovecot_drop = format!(
        "ssl_cert = <{cert_str}\nssl_key = <{key_str}\n"
    );
    crate::fs_atomic::write(
        std::path::Path::new(DOVECOT_TLS_CONF),
        dovecot_drop.as_bytes(),
        0o644,
    )
    .await?;

    exec::run("systemctl", ["reload", "postfix"]).await?;
    exec::run("systemctl", ["reload", "dovecot"]).await?;
    let _ = domain;
    Ok(())
}

pub(crate) async fn cert_expiry(path: &std::path::Path) -> Option<(String, i64)> {
    let out = exec::run(
        "openssl",
        ["x509", "-in", path.to_str()?, "-noout", "-enddate"],
    )
    .await
    .ok()?;
    let line = out.stdout.lines().next()?;
    let after = line.strip_prefix("notAfter=")?.trim().to_string();
    let date_part = after.rsplit_once(' ').map(|(d, _tz)| d).unwrap_or(&after);
    let parsed = chrono::NaiveDateTime::parse_from_str(date_part, "%b %e %H:%M:%S %Y").ok()?;
    let parsed_utc = parsed.and_utc();
    let days = (parsed_utc - chrono::Utc::now()).num_days();
    Some((after, days))
}

pub async fn renewal_loop(state: AppState) {
    loop {
        let _ = scan_and_renew(&state).await;
        tokio::time::sleep(Duration::from_secs(86_400)).await;
    }
}

async fn scan_and_renew(state: &AppState) -> AgentResult<()> {
    reload_nginx_if_due().await;
    let dir = PathBuf::from("/etc/vps-panel/certs");
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let domain = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path().join("fullchain.pem");
        if let Some((_, days)) = cert_expiry(&path).await {
            if days < 30 {
                let default_for_mail = is_default_mail_cert(&domain).await;
                let has_vhost = has_serving_vhost(state, &domain).await;
                if !has_vhost && default_for_mail {
                    if let Err(why) = crate::handlers::dns::verify_public_dns(state, &domain).await {
                        crate::notify::cert_expiry(&state.panel_db, &domain, days);
                        tracing::warn!(
                            domain = %domain,
                            days,
                            reason = %why,
                            "the default mail certificate cannot be renewed: its name does not point here"
                        );
                        continue;
                    }
                }
                if !has_vhost && !default_for_mail {
                    let tenants = mail_tenants_covered(state, &path).await;
                    if tenants.is_empty() {
                        tracing::info!(
                            domain = %domain,
                            days,
                            "skipping renewal: nothing serves this cert (orphaned)"
                        );
                        continue;
                    }
                    for tenant in tenants {
                        if let Err(e) = crate::handlers::mail::ensure_mail_http_vhost(&tenant).await {
                            tracing::warn!(tenant = %tenant, error = %e, "mail cert renewal: helper vhost setup failed");
                            crate::notify::cert_cannot_start(&state.panel_db, &tenant, &e.to_string());
                            continue;
                        }
                        crate::notify::cert_started(&state.panel_db, &tenant);
                        if let Some(task_id) = spawn_mail_cert_task(state, &tenant).await {
                            crate::notify::cert_expiry(&state.panel_db, &domain, days);
                            tracing::info!(
                                tenant = %tenant,
                                cert = %domain,
                                days,
                                task_id = %task_id,
                                "mail-only cert expiring: ordering a mail certificate"
                            );
                        }
                    }
                    continue;
                }
                crate::notify::cert_expiry(&state.panel_db, &domain, days);
                if state.tasks.any_live_kind(&format!("ssl.renew:{domain}")) {
                    continue;
                }
                let names = desired_san_set(state, &domain).await;
                let task = state.tasks.create(&format!("ssl.renew:{domain}"));
                let cfg = state.config.clone();
                let panel_db = state.panel_db.clone();
                let state_clone = state.clone();
                let domain_owned = domain.clone();
                tokio::spawn(async move {
                    task.start();
                    ensure_mail_acme_helpers(&state_clone, &names, &task).await;
                    let acme_email = resolve_acme_email(&panel_db, &cfg);
                    match renew_for_names(&state_clone, &cfg, &acme_email, &domain_owned, &names, &task).await {
                        Ok(_) => {
                            if let Err(e) = regenerate_mail_sni(&state_clone).await {
                                task.log(format!("mail sni regen warning: {e}"));
                            }
                            match reload_nginx_checked().await {
                                Ok(()) => task.finish(true),
                                Err(e) => {
                                    task.log(format!("certificate renewed, but {e}"));
                                    task.finish(false);
                                }
                            }
                        }
                        Err(e) => {
                            task.log(format!("renewal error: {e}"));
                            task.finish(false);
                        }
                    }
                });
            } else {
                crate::notify::cert_expiry(&state.panel_db, &domain, days);
            }
        }
    }
    if let Err(e) = refresh_mail_sni_if_stale(state).await {
        tracing::warn!(error = %e, "mail sni refresh failed");
    }
    Ok(())
}

pub(crate) async fn desired_san_set(state: &AppState, domain: &str) -> Vec<String> {
    let mut names = vec![domain.to_string()];
    let force_www = state
        .panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT force_www_redirect FROM sites WHERE domain = ?1",
                rusqlite::params![domain],
                |row| row.get::<_, i64>(0),
            )
            .or(Ok(0))
        })
        .unwrap_or(0)
        != 0;
    let current = PathBuf::from(format!("/etc/vps-panel/certs/{domain}/fullchain.pem"));
    let www = format!("www.{domain}");
    if force_www || (site_vhost_serves(domain, &www).await && cert_covers(&current, &www).await) {
        names.push(www);
    }
    let mail_host = format!("mail.{domain}");
    let wanted = match mail_domain_lookup(state, domain).await {
        Some(is_tenant) => is_tenant,
        None => cert_covers(&current, &mail_host).await,
    };
    if wanted {
        names.push(mail_host);
    }
    names
}

async fn site_vhost_serves(domain: &str, name: &str) -> bool {
    tokio::fs::read_to_string(format!("/etc/nginx/sites-enabled/site-{domain}"))
        .await
        .is_ok_and(|vhost| vhost_has_server_name(&vhost, name))
}

fn vhost_has_server_name(vhost: &str, name: &str) -> bool {
    let wanted = format!("server_name {name};");
    vhost.lines().any(|line| line.trim() == wanted)
}

async fn has_mail_domain(state: &AppState, domain: &str) -> bool {
    mail_domain_lookup(state, domain).await.unwrap_or(false)
}

async fn mail_domain_lookup(state: &AppState, domain: &str) -> Option<bool> {
    let mut conn = state.mariadb.pool().get_conn().await.ok()?;
    conn.query_drop("USE `mail`").await.ok()?;
    let row: Option<u32> = conn
        .exec_first("SELECT id FROM virtual_domains WHERE name = ?", (domain,))
        .await
        .ok()?;
    Some(row.is_some())
}

const POSTFIX_SNI_MAP: &str = "/etc/postfix/sni-map";
const DOVECOT_SNI_CONF: &str = "/etc/dovecot/conf.d/99-vps-panel-sni.conf";
const LEGACY_DOVECOT_SNI_CONF: &str = "/etc/dovecot/conf.d/97-vps-panel-sni.conf";

pub(crate) async fn cert_san_names(cert_path: &std::path::Path) -> Vec<String> {
    let Some(p) = cert_path.to_str() else {
        return Vec::new();
    };
    let Ok(out) = exec::run("openssl", ["x509", "-in", p, "-noout", "-ext", "subjectAltName"]).await
    else {
        return Vec::new();
    };
    parse_san_names(&out.stdout)
}

pub(crate) fn parse_san_names(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|tok| tok.trim().strip_prefix("DNS:"))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect()
}

pub(crate) async fn cert_covers(cert_path: &std::path::Path, name: &str) -> bool {
    let want = name.to_ascii_lowercase();
    cert_san_names(cert_path).await.iter().any(|n| *n == want)
}

pub(crate) async fn has_serving_vhost(state: &AppState, name: &str) -> bool {
    for candidate in [
        format!("/etc/nginx/sites-enabled/site-{name}"),
        format!("/etc/nginx/sites-enabled/{name}"),
    ] {
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return true;
        }
    }
    let panel_host = live_panel_host(&state.config).await;
    !panel_host.is_empty()
        && name == panel_host
        && tokio::fs::try_exists("/etc/nginx/sites-enabled/vps-panel.conf")
            .await
            .unwrap_or(false)
}

pub(crate) async fn mail_tenants_covered(state: &AppState, cert_path: &std::path::Path) -> Vec<String> {
    let mut tenants = Vec::new();
    for name in cert_san_names(cert_path).await {
        if let Some(tenant) = name.strip_prefix("mail.") {
            if has_mail_domain(state, tenant).await {
                tenants.push(tenant.to_string());
            }
        }
    }
    tenants
}

pub(crate) async fn mail_cert_pair_for(domain: &str) -> Option<(PathBuf, PathBuf)> {
    let host = format!("mail.{domain}");
    let candidates = [
        format!("/etc/vps-panel/certs/{domain}"),
        format!("/etc/vps-panel/certs/{host}"),
        format!("/etc/letsencrypt/live/{domain}"),
        format!("/etc/letsencrypt/live/{host}"),
    ];
    let mut best: Option<(i64, PathBuf, PathBuf)> = None;
    for dir in candidates {
        let full = PathBuf::from(format!("{dir}/fullchain.pem"));
        let key = PathBuf::from(format!("{dir}/privkey.pem"));
        if !(full.exists() && key.exists() && cert_covers(&full, &host).await) {
            continue;
        }
        let days = cert_expiry(&full).await.map(|(_, d)| d).unwrap_or(i64::MIN);
        if best.as_ref().map_or(true, |(best_days, _, _)| days > *best_days) {
            best = Some((days, full, key));
        }
    }
    best.map(|(_, full, key)| (full, key))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailCertPlan {
    Covered,
    ReissueSite,
    Standalone,
}

pub(crate) async fn mail_cert_plan(_state: &AppState, tenant: &str) -> MailCertPlan {
    if let Some((full, _)) = mail_cert_pair_for(tenant).await {
        if let Some((_, days)) = cert_expiry(&full).await {
            if days >= 30 {
                return MailCertPlan::Covered;
            }
        }
    }
    let panel_site_cert =
        PathBuf::from(format!("/etc/vps-panel/certs/{tenant}/fullchain.pem"));
    let site_vhost = format!("/etc/nginx/sites-enabled/site-{tenant}");
    let app_vhost = format!("/etc/nginx/sites-enabled/{tenant}");
    let apex_served = tokio::fs::try_exists(&site_vhost).await.unwrap_or(false)
        || tokio::fs::try_exists(&app_vhost).await.unwrap_or(false);
    if panel_site_cert.exists() && apex_served {
        MailCertPlan::ReissueSite
    } else {
        MailCertPlan::Standalone
    }
}

pub(crate) async fn spawn_mail_cert_task(state: &AppState, tenant: &str) -> Option<String> {
    let plan = mail_cert_plan(state, tenant).await;
    if plan == MailCertPlan::Covered {
        if let Err(e) = regenerate_mail_sni(state).await {
            tracing::warn!(tenant, error = %e, "mail sni regen failed");
        }
        return None;
    }
    for kind in [
        format!("sites.ssl:{tenant}"),
        format!("ssl.renew:{tenant}"),
        format!("ssl.issue:{tenant}"),
        format!("mail.ssl:{tenant}"),
    ] {
        if state.tasks.any_live_kind(&kind) {
            tracing::info!(
                tenant,
                %kind,
                "mail cert: an SSL task for this domain is already running; not starting another"
            );
            return None;
        }
    }

    let host = format!("mail.{tenant}");
    let (primary, mut names) = match plan {
        MailCertPlan::ReissueSite => (tenant.to_string(), desired_san_set(state, tenant).await),
        _ => (host.clone(), Vec::new()),
    };
    if !names.contains(&host) {
        names.push(host.clone());
    }

    let task = state.tasks.create(&format!("mail.ssl:{tenant}"));
    let task_id = task.id.clone();
    let cfg = state.config.clone();
    let panel_db = state.panel_db.clone();
    let state_clone = state.clone();
    tokio::spawn(async move {
        task.start();
        task.log(match plan {
            MailCertPlan::ReissueSite => {
                format!("re-issuing the {primary} certificate so it also covers {host}")
            }
            _ => format!("ordering a standalone certificate for {host}"),
        });
        let acme_email = resolve_acme_email(&panel_db, &cfg);
        if !run_acme_preflight(&state_clone, &names, &task).await {
            task.finish(false);
            return;
        }
        match issue_for_names(&cfg, &acme_email, &primary, &names, &task).await {
            Ok(()) => {
                if plan == MailCertPlan::ReissueSite {
                    let _ = exec::run("systemctl", ["reload", "nginx"]).await;
                }
                match regenerate_mail_sni(&state_clone).await {
                    Ok(()) => task.log(format!(
                        "postfix and dovecot now present the new certificate for {host}"
                    )),
                    Err(e) => task.log(format!("mail sni regen warning: {e}")),
                }
                task.finish(true);
            }
            Err(e) => {
                task.log(format!("error: {e}"));
                task.finish(false);
            }
        }
    });
    Some(task_id)
}

pub(crate) async fn regenerate_mail_sni(state: &AppState) -> AgentResult<()> {
    let Some(sni) = build_mail_sni(state).await else {
        return Ok(());
    };
    write_mail_sni(&sni).await
}

pub(crate) async fn refresh_mail_sni_if_stale(state: &AppState) -> AgentResult<bool> {
    let Some(sni) = build_mail_sni(state).await else {
        return Ok(false);
    };
    let current = tokio::fs::read_to_string(DOVECOT_SNI_CONF).await.unwrap_or_default();
    let mut stale = current != sni.dovecot
        || tokio::fs::metadata(LEGACY_DOVECOT_SNI_CONF).await.is_ok();
    if !stale && sni.wired > 0 {
        let map_built = tokio::fs::metadata(format!("{POSTFIX_SNI_MAP}.db"))
            .await
            .and_then(|m| m.modified())
            .ok();
        match map_built {
            None => stale = true,
            Some(built) => {
                for file in &sni.files {
                    if let Ok(changed) = tokio::fs::metadata(file).await.and_then(|m| m.modified()) {
                        if changed > built {
                            stale = true;
                            break;
                        }
                    }
                }
            }
        }
    }
    if !stale {
        return Ok(false);
    }
    write_mail_sni(&sni).await?;
    Ok(true)
}

struct MailSni {
    postfix: String,
    dovecot: String,
    files: Vec<PathBuf>,
    wired: u32,
}

async fn build_mail_sni(state: &AppState) -> Option<MailSni> {
    let mut conn = state.mariadb.pool().get_conn().await.ok()?;
    if conn.query_drop("USE `mail`").await.is_err() {
        return None;
    }
    let domains: Vec<String> = match conn
        .query("SELECT name FROM virtual_domains ORDER BY name")
        .await
    {
        Ok(domains) => domains,
        Err(e) => {
            tracing::warn!(error = %e, "mail sni: the mail domains could not be read; maps left as they are");
            return None;
        }
    };
    drop(conn);

    let mut postfix_lines = String::new();
    let mut dovecot_blocks = String::new();
    let mut files = Vec::new();
    let mut wired = 0u32;
    for domain in &domains {
        let Some((full, key)) = mail_cert_pair_for(domain).await else {
            tracing::info!(
                tenant = %domain,
                "mail sni: no certificate covers mail.{domain}; keeping the default cert for it"
            );
            continue;
        };
        let host = format!("mail.{domain}");
        let full_str = full.to_string_lossy();
        let key_str = key.to_string_lossy();
        postfix_lines.push_str(&format!("{host} {key_str} {full_str}\n"));
        dovecot_blocks.push_str(&format!(
            "local_name {host} {{\n  ssl_cert = <{full_str}\n  ssl_key = <{key_str}\n}}\n"
        ));
        files.push(full);
        files.push(key);
        wired += 1;
    }
    Some(MailSni {
        postfix: postfix_lines,
        dovecot: dovecot_blocks,
        files,
        wired,
    })
}

async fn write_mail_sni(sni: &MailSni) -> AgentResult<()> {
    let wired = sni.wired;
    fs_atomic::write(
        std::path::Path::new(POSTFIX_SNI_MAP),
        sni.postfix.as_bytes(),
        0o644,
    )
    .await?;
    fs_atomic::write(
        std::path::Path::new(DOVECOT_SNI_CONF),
        sni.dovecot.as_bytes(),
        0o644,
    )
    .await?;
    let _ = tokio::fs::remove_file(LEGACY_DOVECOT_SNI_CONF).await;

    if let Err(e) = exec::run("postmap", ["-F", &format!("hash:{POSTFIX_SNI_MAP}")]).await {
        tracing::warn!("postmap failed (postfix not installed?): {e}");
        return Ok(());
    }

    let _ = exec::run(
        "postconf",
        ["-e", &format!("tls_server_sni_maps=hash:{POSTFIX_SNI_MAP}")],
    )
    .await;

    let _ = exec::run("systemctl", ["reload", "postfix"]).await;
    let _ = exec::run("systemctl", ["reload", "dovecot"]).await;

    tracing::info!(wired, "regenerated mail SNI maps");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        format_stuck_order, names_cert_of, parse_san_names, renewal_retry_names, renewal_suspects,
        unvalidated_names, vhost_has_server_name, TokenFiles,
    };

    fn auth(name: &str, status: &str, challenge: &str) -> instant_acme::Authorization {
        serde_json::from_value(serde_json::json!({
            "identifier": {"type": "dns", "value": name},
            "status": status,
            "challenges": [{"type": "http-01", "url": "https://ca/c", "token": "t", "status": challenge}],
        }))
        .unwrap()
    }

    #[test]
    fn a_certificate_is_in_use_while_the_mail_servers_name_it() {
        let postfix = "/etc/vps-panel/certs/old.example.com/fullchain.pem\n";
        let dovecot = "ssl_cert = </etc/vps-panel/certs/old.example.com/fullchain.pem\nssl_key = </etc/vps-panel/certs/old.example.com/privkey.pem\n";
        assert!(names_cert_of(postfix, "", "old.example.com"));
        assert!(names_cert_of("", dovecot, "old.example.com"));
        for other in ["example.com", "old.example", "new.example.com"] {
            assert!(!names_cert_of(postfix, dovecot, other), "{other}");
        }
        assert!(!names_cert_of("", "", "old.example.com"));
    }

    #[test]
    fn stuck_order_names_the_pending_challenge_and_port_80() {
        let auths = vec![
            auth("node1.example.com", "pending", "processing"),
            auth("www.example.com", "valid", "valid"),
        ];
        let detail = format_stuck_order(&auths);
        assert!(detail.starts_with("node1.example.com http-01 processing."), "{detail}");
        assert!(!detail.contains("www.example.com"));
        assert!(detail.contains("port 80"));
    }

    #[test]
    fn stuck_order_with_every_name_valid_blames_the_ca() {
        let detail = format_stuck_order(&[auth("a.example.com", "valid", "valid")]);
        assert_eq!(detail, "every name validated, waiting on the CA");
    }

    #[test]
    fn token_files_are_removed_on_drop() {
        let dir = std::env::temp_dir().join(format!("acme-tok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tok");
        std::fs::write(&file, "x").unwrap();
        drop(TokenFiles(vec![file.clone()]));
        assert!(!file.exists());
        let _ = std::fs::remove_dir(&dir);
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_failed_renewal_is_retried_without_the_names_that_do_not_point_here() {
        let names = list(&["example.com", "www.example.com", "mail.example.com"]);

        let suspects = renewal_suspects("example.com", &names, &list(&["www.example.com"]));
        assert_eq!(suspects, list(&["www.example.com"]));
        assert_eq!(
            renewal_retry_names("example.com", &names, &suspects),
            Some(list(&["example.com", "mail.example.com"]))
        );

        let all = list(&["EXAMPLE.com", "www.example.com", "mail.example.com"]);
        assert_eq!(
            renewal_suspects("example.com", &names, &all),
            list(&["www.example.com", "mail.example.com"])
        );
        assert_eq!(
            renewal_retry_names("example.com", &names, &list(&["example.com", "www.example.com"])),
            Some(list(&["example.com", "mail.example.com"]))
        );

        assert_eq!(renewal_retry_names("example.com", &names, &[]), None);
        assert!(renewal_suspects("example.com", &names, &[]).is_empty());
        let single = list(&["example.com"]);
        assert!(renewal_suspects("example.com", &single, &single).is_empty());
    }

    #[test]
    fn the_names_an_invalid_order_did_not_validate() {
        use instant_acme::{Authorization, AuthorizationStatus, Identifier};
        let auth = |name: &str, status| Authorization {
            identifier: Identifier::Dns(name.to_string()),
            status,
            challenges: Vec::new(),
        };
        let auths = [
            auth("example.com", AuthorizationStatus::Valid),
            auth("WWW.example.com", AuthorizationStatus::Invalid),
            auth("mail.example.com", AuthorizationStatus::Pending),
        ];
        assert_eq!(unvalidated_names(&auths), list(&["www.example.com", "mail.example.com"]));
        assert!(unvalidated_names(&auths[..1]).is_empty());
    }

    #[test]
    fn finds_the_www_block_of_a_site_vhost() {
        let vhost = "server {\n    listen 80;\n    server_name example.org;\n}\n\
                     server {\n    listen 80;\n    server_name www.example.org;\n}\n";
        assert!(vhost_has_server_name(vhost, "www.example.org"));
        assert!(vhost_has_server_name(vhost, "example.org"));
        assert!(!vhost_has_server_name(vhost, "www.example.org.au"));
        assert!(!vhost_has_server_name("server_name example.org;\n", "www.example.org"));
    }

    #[test]
    fn parses_openssl_san_output() {
        let text = "X509v3 Subject Alternative Name: \n    DNS:example.org, DNS:www.example.org\n";
        assert_eq!(parse_san_names(text), vec!["example.org", "www.example.org"]);
        assert!(parse_san_names("").is_empty());
        assert_eq!(parse_san_names("DNS:Mail.Example.COM"), vec!["mail.example.com"]);
    }
}
