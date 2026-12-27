use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::ipc::tasks::TaskHandle;
use crate::ipc::TaskAccepted;
use crate::nginx_template::{panel_public_locations, PanelVhostTemplate, ACME_WEBROOT};
use crate::state::AppState;
use askama::Template;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Serialize)]
pub struct ServiceState {
    pub name: &'static str,
    pub package: &'static str,
    pub unit: &'static str,
    pub installed: bool,
    pub active: bool,
    pub enabled: bool,
    pub quick_install_slug: Option<&'static str>,
}

struct ServiceSpec {
    name: &'static str,
    package: &'static str,
    unit: &'static str,
    quick_install_slug: Option<&'static str>,
}

const CORE_SERVICES: &[ServiceSpec] = &[
    ServiceSpec {
        name: "nginx",
        package: "nginx",
        unit: "nginx",
        quick_install_slug: Some("nginx"),
    },
    ServiceSpec {
        name: "mariadb",
        package: "mariadb-server",
        unit: "mariadb",
        quick_install_slug: Some("mariadb"),
    },
    ServiceSpec {
        name: "postfix",
        package: "postfix",
        unit: "postfix",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "dovecot",
        package: "dovecot-core",
        unit: "dovecot",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "pdns",
        package: "pdns-server",
        unit: "pdns",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "rspamd",
        package: "rspamd",
        unit: "rspamd",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "fail2ban",
        package: "fail2ban",
        unit: "fail2ban",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "vps-panel-agent",
        package: "",
        unit: "vps-panel-agent",
        quick_install_slug: None,
    },
    ServiceSpec {
        name: "vps-panel",
        package: "",
        unit: "vps-panel",
        quick_install_slug: None,
    },
];

async fn dpkg_installed(pkg: &str) -> bool {
    if pkg.is_empty() {
        return true;
    }
    Command::new("dpkg-query")
        .args(["-W", "-f=${Status}", pkg])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .map(|o| o.status.success() && dpkg_status_installed(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false)
}

fn dpkg_status_installed(status: &str) -> bool {
    status.split_whitespace().nth(2) == Some("installed")
}

async fn systemd_is(verb: &str, unit: &str) -> bool {
    let out = Command::new("systemctl")
        .args([verb, unit])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim() == verb_to_state(verb),
        Err(_) => false,
    }
}

fn verb_to_state(verb: &str) -> &'static str {
    match verb {
        "is-active" => "active",
        "is-enabled" => "enabled",
        _ => "",
    }
}

pub async fn services_status() -> AgentResult<Json<Vec<ServiceState>>> {
    let lookups = CORE_SERVICES.iter().map(|spec| async move {
        let (installed, active, enabled) = tokio::join!(
            dpkg_installed(spec.package),
            systemd_is("is-active", spec.unit),
            systemd_is("is-enabled", spec.unit),
        );
        ServiceState {
            name: spec.name,
            package: spec.package,
            unit: spec.unit,
            installed,
            active,
            enabled,
            quick_install_slug: spec.quick_install_slug,
        }
    });
    let rows = join_all(lookups).await;
    Ok(Json(rows))
}

const ENV_PATH: &str = "/etc/vps-panel/.env";
const DOVECOT_CONF: &str = "/etc/dovecot/conf.d/99-vps-panel.conf";
const NGINX_VHOST: &str = "/etc/nginx/sites-available/vps-panel.conf";

#[derive(Deserialize)]
pub struct PanelHostReq {
    pub host: String,
    #[serde(default = "default_true")]
    pub create_parent_zone: bool,
    #[serde(default = "default_true")]
    pub issue_ssl: bool,
}

fn default_true() -> bool {
    true
}

pub async fn set_panel_host(
    State(state): State<AppState>,
    Json(req): Json<PanelHostReq>,
) -> AgentResult<Json<TaskAccepted>> {
    let host = req.host.trim().to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host).to_string();
    if !host.is_empty() {
        validate_fqdn(&host)?;
        let app: Option<String> = state
            .panel_db
            .with(|conn| {
                conn.query_row(
                    "SELECT name FROM apps WHERE subdomain = ?1",
                    rusqlite::params![&host],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })
            })
            .unwrap_or(None);
        if let Some(app) = app {
            return Err(AgentError::Conflict(format!(
                "{host} is the domain of app \"{app}\"; move the app to another domain first"
            )));
        }
    }

    let kind_suffix = if host.is_empty() { "ip-only" } else { host.as_str() };
    let task = state.tasks.create_alone(
        &format!("system:panel-host:{kind_suffix}"),
        &["system:panel-host:"],
    )?;
    let task_id = task.id.clone();
    let state_clone = state.clone();
    let cfg = state.config.clone();
    let panel_db = state.panel_db.clone();
    let create_parent_zone = req.create_parent_zone;
    let issue_ssl_opt = req.issue_ssl;

    tokio::spawn(async move {
        task.start();
        match run_panel_host_task(
            &state_clone,
            &cfg,
            &panel_db,
            host,
            create_parent_zone,
            issue_ssl_opt,
            &task,
        )
        .await
        {
            Ok(()) => task.finish(true),
            Err(e) => {
                task.log(format!("error: {e}"));
                task.finish(false);
            }
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

async fn run_panel_host_task(
    state: &AppState,
    cfg: &crate::config::Config,
    panel_db: &crate::db::PanelDb,
    host: String,
    create_parent_zone: bool,
    issue_ssl_opt: bool,
    task: &TaskHandle,
) -> AgentResult<()> {
    let ip_only = host.is_empty();
    if ip_only {
        task.log("switching to IP-only mode (no FQDN)".to_string());
    } else {
        task.log(format!("setting panel hostname to {host}"));
    }

    let (mail_host, server_name, default_server, env_host) = if ip_only {
        let mail = system_mail_host().await;
        let ip = crate::server_ip::ipv4_on_interfaces()
            .await
            .unwrap_or_else(|| "127.0.0.1".to_string());
        (mail, "_".to_string(), true, ip)
    } else {
        (
            host.clone(),
            host.clone(),
            !other_default_server().await,
            host.clone(),
        )
    };

    let before = PanelHostBefore::read().await;
    let facts_before = crate::server_ip::ipv4_facts(&cfg.panel_host).await;
    let http_body = render_panel_vhost(&server_name, default_server, None)?;
    let cert_path = format!("/etc/vps-panel/certs/{host}/fullchain.pem");
    let key_path = format!("/etc/vps-panel/certs/{host}/privkey.pem");
    let on_https_now = before
        .vhost
        .as_deref()
        .is_some_and(|vhost| panel_vhost_serves_https(&String::from_utf8_lossy(vhost), &host));
    let https_body = if !ip_only && issue_ssl_opt && on_https_now && panel_cert_usable(&host).await {
        Some(render_panel_vhost(
            &server_name,
            default_server,
            Some((&cert_path, &key_path)),
        )?)
    } else {
        None
    };
    let written: AgentResult<bool> = async {
        task.log("rewriting /etc/vps-panel/.env (COOKIE_SECURE=0)".to_string());
        let env_after = rewrite_env(&env_host, "0").await?;
        fs_atomic::write(std::path::Path::new(ENV_PATH), env_after.as_bytes(), 0o640).await?;

        task.log(format!("setting Postfix myhostname={mail_host}"));
        exec::run("postconf", ["-e", &format!("myhostname = {mail_host}")]).await?;

        task.log(format!(
            "setting Dovecot postmaster_address=postmaster@{mail_host}"
        ));
        let dovecot = tokio::fs::read_to_string(DOVECOT_CONF).await?;
        let dovecot_after = replace_postmaster(&dovecot, &mail_host);
        if dovecot_after != dovecot {
            fs_atomic::write(
                std::path::Path::new(DOVECOT_CONF),
                dovecot_after.as_bytes(),
                0o644,
            )
            .await?;
        }

        task.log(if https_body.is_some() {
            "rewriting /etc/nginx/sites-available/vps-panel.conf (HTTPS stays on: the certificate on disk is valid)"
                .to_string()
        } else {
            "rewriting /etc/nginx/sites-available/vps-panel.conf".to_string()
        });
        crate::handlers::panel_access::ensure_file().await?;
        let first_body = https_body.as_deref().unwrap_or(&http_body);
        fs_atomic::write(std::path::Path::new(NGINX_VHOST), first_body.as_bytes(), 0o644).await?;

        task.log("nginx -t && systemctl reload nginx".to_string());
        match exec::run("nginx", ["-t"]).await {
            Ok(_) => Ok(https_body.is_some()),
            Err(e) if https_body.is_some() => {
                task.log(format!(
                    "nginx -t refused the vhost with the certificate on disk ({e}); trying the HTTP-only vhost"
                ));
                fs_atomic::write(std::path::Path::new(NGINX_VHOST), http_body.as_bytes(), 0o644)
                    .await?;
                exec::run("nginx", ["-t"]).await?;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    .await;
    let https_from_start = match written {
        Ok(https) => https,
        Err(e) => {
            task.log("putting .env, the mail settings and the panel vhost back as they were".to_string());
            before.restore().await;
            return Err(e);
        }
    };
    let nginx_body: &str = match &https_body {
        Some(body) if https_from_start => body,
        _ => &http_body,
    };
    if !ip_only {
        if let Err(e) = take_over_site(panel_db, &host, task).await {
            task.log(format!(
                "warning: could not remove the site that had this name ({e}); \
                 nginx may keep serving it instead of the panel"
            ));
        }
    }
    let _ = exec::run("systemctl", ["reload", "nginx"]).await;
    task.log("restarting postfix and dovecot".to_string());
    let _ = exec::run("systemctl", ["restart", "postfix"]).await;
    let _ = exec::run("systemctl", ["restart", "dovecot"]).await;

    if !ip_only {
        task.log("checking managed PowerDNS zones".to_string());
        let zone_names = crate::handlers::dns::list_zone_names(state)
            .await
            .unwrap_or_default();
        let facts_now = crate::server_ip::ipv4_facts(&cfg.panel_host).await;
        let ipv4 = panel_name_ipv4(&facts_before, &facts_now);
        let labels: Vec<&str> = host.split('.').collect();
        let zone = if zone_names.iter().any(|z| z == &host) {
            Some(host.clone())
        } else if let Some(parent) = find_parent_managed(&host, &zone_names) {
            Some(parent)
        } else if labels.len() >= 3 && create_parent_zone {
            let parent_name = labels[1..].join(".");
            task.log(format!("creating parent zone {parent_name}"));
            match crate::handlers::dns::create_zone_inner(
                state,
                crate::handlers::dns::CreateZone {
                    name: parent_name.clone(),
                    seed_ip: ipv4.clone(),
                    ipv6: None,
                },
            )
            .await
            {
                Ok(parent_zone) => {
                    task.log(format!(
                        "created zone {} with {} records",
                        parent_zone.name, parent_zone.records
                    ));
                    Some(parent_name)
                }
                Err(e) => {
                    task.log(dns_step_warning(&host, &e));
                    None
                }
            }
        } else if labels.len() >= 3 {
            task.log(format!(
                "no managed zone for {host} and creating one is off: DNS left to you"
            ));
            None
        } else {
            task.log(format!("creating PowerDNS zone {host}"));
            match crate::handlers::dns::create_zone_inner(
                state,
                crate::handlers::dns::CreateZone {
                    name: host.clone(),
                    seed_ip: ipv4.clone(),
                    ipv6: None,
                },
            )
            .await
            {
                Ok(z) => {
                    task.log(format!("created zone {} with {} records", z.name, z.records));
                    Some(host.clone())
                }
                Err(e) => {
                    task.log(dns_step_warning(&host, &e));
                    None
                }
            }
        };
        keep_pdns_addresses(&facts_now.interfaces).await;
        if let Some(zone) = zone {
            let kept = own_a_record(state, &zone, &host, &facts_now).await;
            match kept.or(ipv4) {
                None => task.log(format!(
                    "warning: this server's public IPv4 address is not known, so DNS for {host} was left as it is; add an A record with that address yourself"
                )),
                Some(ip) => {
                    let ipv6s = server_ipv6s().await;
                    match crate::handlers::dns::point_name_here(state, &zone, &host, &ip, &ipv6s).await {
                        Ok(lines) => lines.into_iter().for_each(|line| task.log(line)),
                        Err(e) => task.log(dns_step_warning(&host, &e)),
                    }
                }
            }
        }
    }

    let mut ssl_ok = false;
    if !ip_only && issue_ssl_opt {
        task.log(format!("verifying public DNS for {host}"));
        match crate::handlers::dns::preflight_acme_dns(state, &host, task).await {
            Ok(()) => {
                task.log("public DNS check passed".to_string());
                let acme_email = crate::handlers::ssl::resolve_acme_email(panel_db, cfg);
                task.log(format!(
                    "requesting Let's Encrypt cert for {host} ({acme_email})"
                ));
                match crate::handlers::ssl::issue_for_names(
                    cfg,
                    &acme_email,
                    &host,
                    &[host.clone()],
                    task,
                )
                .await
                {
                    Ok(()) => {
                        task.log("certificate issued".to_string());
                        ssl_ok = true;
                    }
                    Err(e) if panel_cert_usable(&host).await => {
                        task.log(format!(
                            "SSL issuance failed: {e} — keeping the certificate already on disk, it is still valid"
                        ));
                        ssl_ok = true;
                    }
                    Err(e) => {
                        task.log(format!(
                            "SSL issuance failed: {e} — keeping COOKIE_SECURE=0 so HTTP login still works"
                        ));
                    }
                }
            }
            Err(e) => {
                task.log(format!(
                    "skipping SSL: {e} — keeping COOKIE_SECURE=0 so HTTP login still works"
                ));
            }
        }
    }

    if ssl_ok {
        task.log("re-rendering nginx vhost with SSL enabled".to_string());
        let secured: AgentResult<()> = async {
            crate::handlers::panel_access::ensure_file().await?;
            let body = render_panel_vhost(
                &host,
                !other_default_server().await,
                Some((&cert_path, &key_path)),
            )?;
            fs_atomic::write(std::path::Path::new(NGINX_VHOST), body.as_bytes(), 0o644).await?;

            task.log("nginx -t && systemctl reload nginx (SSL)".to_string());
            exec::run("nginx", ["-t"]).await?;
            Ok(())
        }
        .await;
        match secured {
            Ok(()) => {
                let _ = exec::run("systemctl", ["reload", "nginx"]).await;

                task.log("rewiring postfix/dovecot to use the new cert".to_string());
                let cert_dir = std::path::PathBuf::from(format!("/etc/vps-panel/certs/{host}"));
                match crate::handlers::ssl::apply_mail_cert(&host, &cert_dir).await {
                    Ok(_) => {
                        let webmail = crate::handlers::quick_install::roundcube_mail_host().await;
                        if let Some(line) =
                            webmail_name_warning(webmail.as_deref(), before.myhostname.as_deref(), &host)
                        {
                            task.log(line);
                        }
                    }
                    Err(e) => task.log(format!("mail cert update warning: {e}")),
                }

                task.log("flipping COOKIE_SECURE=1".to_string());
                let flipped = match rewrite_env(&host, "1").await {
                    Ok(env_after) => {
                        fs_atomic::write(
                            std::path::Path::new(ENV_PATH),
                            env_after.as_bytes(),
                            0o640,
                        )
                        .await
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = flipped {
                    task.log(format!("warning: COOKIE_SECURE stays 0: {e}"));
                }
            }
            Err(e) => {
                task.log(format!(
                    "the vhost with SSL was refused, so the panel stays on HTTP: {e}"
                ));
                panel_vhost_to_http(&http_body, nginx_body, task).await;
            }
        }
    } else if https_from_start {
        task.log(
            "putting the panel vhost back on HTTP only, so the panel can be reached by IP".to_string(),
        );
        panel_vhost_to_http(&http_body, nginx_body, task).await;
    }

    tokio::spawn(crate::handlers::mail_ip::ensure_at_startup(state.clone()));

    task.log("scheduling panel restart in 5s".to_string());
    let _ = exec::run("systemctl", ["stop", "vps-panel-restart-after-rename.timer"]).await;
    if let Err(e) = exec::run(
        "systemd-run",
        [
            "--on-active=5",
            "--collect",
            "--unit=vps-panel-restart-after-rename.timer",
            "--",
            "systemctl",
            "restart",
            "vps-panel.service",
        ],
    )
    .await
    {
        return Err(AgentError::Other(anyhow::anyhow!(
            "the panel restart could not be scheduled ({e}). Run `systemctl restart vps-panel` on the server to finish"
        )));
    }

    task.log("done".to_string());
    Ok(())
}

fn panel_name_ipv4(
    before: &crate::server_ip::Ipv4Facts,
    now: &crate::server_ip::Ipv4Facts,
) -> Option<String> {
    if now.own_public().is_some() {
        return now.address();
    }
    match (before.address(), now.address()) {
        (Some(old), Some(new)) if old != new => None,
        (old, new) => old.or(new),
    }
}

fn a_record_here(
    records: &[crate::handlers::dns::ZoneRec],
    host: &str,
    facts: &crate::server_ip::Ipv4Facts,
) -> Option<String> {
    records
        .iter()
        .filter(|r| r.rtype == "A" && !r.disabled && r.name.eq_ignore_ascii_case(host))
        .map(|r| r.content.trim())
        .find(|ip| crate::server_ip::is_public_v4(ip) && facts.on_interface(ip))
        .map(str::to_string)
}

async fn own_a_record(
    state: &AppState,
    zone: &str,
    host: &str,
    facts: &crate::server_ip::Ipv4Facts,
) -> Option<String> {
    use mysql_async::prelude::Queryable;
    let mut conn = crate::handlers::dns::pdns_conn(state).await.ok()?;
    let zone_id: u32 = conn
        .exec_first("SELECT id FROM domains WHERE name = ?", (zone,))
        .await
        .ok()??;
    let records = crate::handlers::dns::zone_records(&mut conn, zone_id).await.ok()?;
    a_record_here(&records, host, facts)
}

fn webmail_name_warning(webmail: Option<&str>, old: Option<&str>, new: &str) -> Option<String> {
    let webmail = webmail?;
    if webmail.eq_ignore_ascii_case(new) || !old.is_some_and(|o| o.eq_ignore_ascii_case(webmail)) {
        return None;
    }
    Some(format!(
        "warning: Roundcube webmail still signs in to {webmail}, and the mail certificate is now for {new}. \
         People cannot sign in to webmail until you open Roundcube settings on the Apps page, set the mail host to {new} and save"
    ))
}

struct PanelHostBefore {
    env: Option<Vec<u8>>,
    vhost: Option<Vec<u8>>,
    dovecot: Option<Vec<u8>>,
    myhostname: Option<String>,
}

impl PanelHostBefore {
    async fn read() -> Self {
        PanelHostBefore {
            env: tokio::fs::read(ENV_PATH).await.ok(),
            vhost: tokio::fs::read(NGINX_VHOST).await.ok(),
            dovecot: tokio::fs::read(DOVECOT_CONF).await.ok(),
            myhostname: exec::run("postconf", ["-h", "myhostname"])
                .await
                .ok()
                .map(|out| out.stdout.trim().to_string())
                .filter(|name| !name.is_empty()),
        }
    }

    async fn restore(&self) {
        for (path, before, mode) in [
            (ENV_PATH, &self.env, 0o640),
            (NGINX_VHOST, &self.vhost, 0o644),
            (DOVECOT_CONF, &self.dovecot, 0o644),
        ] {
            let path = std::path::Path::new(path);
            let now = tokio::fs::read(path).await.ok();
            if now == *before {
                continue;
            }
            let _ = match before {
                Some(body) => fs_atomic::write(path, body, mode).await,
                None => fs_atomic::remove_if_exists(path).await,
            };
        }
        if let Some(name) = &self.myhostname {
            let _ = exec::run("postconf", ["-e", &format!("myhostname = {name}")]).await;
        }
    }
}

fn panel_vhost_serves_https(vhost: &str, host: &str) -> bool {
    let server_name = format!("server_name {host};");
    let mut lines = vhost.lines().map(str::trim);
    lines.clone().any(|l| l == server_name)
        && lines.any(|l| {
            l.strip_prefix("listen")
                .is_some_and(|rest| rest.starts_with([' ', '\t']) && rest.contains("443"))
        })
}

async fn panel_vhost_to_http(http_body: &str, loaded: &str, task: &TaskHandle) {
    let path = std::path::Path::new(NGINX_VHOST);
    let _ = fs_atomic::write(path, http_body.as_bytes(), 0o644).await;
    match exec::run("nginx", ["-t"]).await {
        Ok(_) => {
            let _ = exec::run("systemctl", ["reload", "nginx"]).await;
        }
        Err(e) => {
            task.log(format!(
                "warning: nginx -t refused the HTTP-only vhost too ({e}); the vhost from before is back"
            ));
            let _ = fs_atomic::write(path, loaded.as_bytes(), 0o644).await;
        }
    }
}

fn dns_step_warning(host: &str, e: &AgentError) -> String {
    format!("warning: DNS for {host} was not set up ({e}); add the record yourself")
}

async fn panel_cert_usable(host: &str) -> bool {
    let dir = std::path::PathBuf::from(format!("/etc/vps-panel/certs/{host}"));
    let cert = dir.join("fullchain.pem");
    if !cert.exists() || !dir.join("privkey.pem").exists() {
        return false;
    }
    crate::handlers::ssl::cert_covers(&cert, host).await
        && crate::handlers::ssl::cert_expiry(&cert)
            .await
            .is_some_and(|(_, days)| days >= 1)
}

fn find_parent_managed(host: &str, zone_names: &[String]) -> Option<String> {
    let labels: Vec<&str> = host.split('.').collect();
    for i in 1..labels.len() {
        let candidate = labels[i..].join(".");
        if zone_names.iter().any(|z| z == &candidate) {
            return Some(candidate);
        }
    }
    None
}

async fn take_over_site(
    panel_db: &crate::db::PanelDb,
    host: &str,
    task: &TaskHandle,
) -> AgentResult<()> {
    let available = std::path::PathBuf::from(format!("/etc/nginx/sites-available/site-{host}"));
    let enabled = std::path::PathBuf::from(format!("/etc/nginx/sites-enabled/site-{host}"));
    let had_vhost = tokio::fs::symlink_metadata(&available).await.is_ok()
        || tokio::fs::symlink_metadata(&enabled).await.is_ok();
    fs_atomic::remove_if_exists(&enabled).await?;
    fs_atomic::remove_if_exists(&available).await?;
    let _ = crate::handlers::redirects::remove_domain_files(host).await;
    let rows = panel_db
        .with(|conn| {
            let sites = conn.execute("DELETE FROM sites WHERE domain = ?1", rusqlite::params![host])?;
            let redirects =
                conn.execute("DELETE FROM redirects WHERE domain = ?1", rusqlite::params![host])?;
            Ok(sites + redirects)
        })
        .unwrap_or(0);
    if had_vhost || rows > 0 {
        task.log(format!(
            "{host} was a site under Domains: removed that site so the panel serves the name \
             (DNS records and certificates kept)"
        ));
    }
    Ok(())
}

async fn server_ipv6s() -> Vec<String> {
    let Ok(out) = exec::run("ip", ["-6", "-o", "addr", "show", "scope", "global"]).await else {
        return Vec::new();
    };
    out.stdout
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            it.find(|t| *t == "inet6")?;
            let addr = it.next()?.split('/').next()?;
            addr.parse::<std::net::Ipv6Addr>().ok().map(|a| a.to_string())
        })
        .collect()
}

const PDNS_CONF: &str = "/etc/powerdns/pdns.conf";

fn pdns_conf_for(conf: &str, own: &[String], port_taken: &[String]) -> Option<String> {
    let setting = |l: &str| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()));
    let current = conf
        .lines()
        .filter_map(setting)
        .filter(|(k, _)| k == "local-address")
        .last()?
        .1;
    let list = current.strip_suffix(",::").unwrap_or(&current);
    let listed: Vec<&str> = list.strip_suffix(",127.0.0.1")?.split(',').collect();
    if !listed.iter().all(|a| crate::server_ip::parse_ipv4(a).is_some_and(|ip| ip != "0.0.0.0")) {
        return None;
    }
    let added: Vec<&str> = own
        .iter()
        .map(String::as_str)
        .filter(|a| !listed.contains(a) && !port_taken.iter().any(|t| t == a))
        .collect();
    let has_nonexist = conf.lines().filter_map(setting).any(|(k, _)| k == "local-address-nonexist-fail");
    if added.is_empty() && has_nonexist {
        return None;
    }
    let wanted = [listed, added].concat().join(",") + &current[list.len() - ",127.0.0.1".len()..];
    let mut out = String::new();
    for line in conf.lines() {
        if setting(line).is_some_and(|(k, _)| k == "local-address") {
            out.push_str(&format!("local-address={wanted}\n"));
            if !has_nonexist {
                out.push_str("local-address-nonexist-fail=no\n");
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    Some(out)
}

fn addresses_on_port_53(ss: &str) -> Vec<String> {
    ss.lines()
        .filter_map(|l| l.split_whitespace().find_map(|w| w.strip_suffix(":53")))
        .map(|a| a.split('%').next().unwrap_or(a).to_string())
        .collect()
}

#[cfg(unix)]
async fn write_pdns_conf(content: &str, gid: u32) -> AgentResult<()> {
    let path = std::path::Path::new(PDNS_CONF);
    fs_atomic::write(path, content.as_bytes(), 0o640).await?;
    fs_atomic::chown_blocking(path, 0, gid)
}

#[cfg(unix)]
async fn keep_pdns_addresses(interfaces: &[(String, String)]) {
    use std::os::unix::fs::MetadataExt;
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.lock().await;
    let Ok(conf) = tokio::fs::read_to_string(PDNS_CONF).await else {
        return;
    };
    let Ok(meta) = tokio::fs::metadata(PDNS_CONF).await else {
        return;
    };
    if interfaces.is_empty() || !systemd_is("is-enabled", "pdns.service").await {
        return;
    }
    let own: Vec<String> = interfaces.iter().map(|(_, ip)| ip.clone()).collect();
    let taken = match exec::run("ss", ["-Hltun", "sport = :53"]).await {
        Ok(out) => addresses_on_port_53(&out.stdout),
        Err(_) => return,
    };
    let Some(wanted) = pdns_conf_for(&conf, &own, &taken) else {
        return;
    };
    if let Err(e) = write_pdns_conf(&wanted, meta.gid()).await {
        tracing::warn!(error = %e, "could not update the PowerDNS address list");
        return;
    }
    let restarted = exec::run("systemctl", ["restart", "pdns.service"]).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    if restarted.is_ok() && systemd_is("is-active", "pdns.service").await {
        tracing::info!("PowerDNS now listens on this server's current addresses");
        return;
    }
    tracing::warn!("PowerDNS did not start with the new address list; the previous one is put back");
    if let Err(e) = write_pdns_conf(&conf, meta.gid()).await {
        tracing::warn!(error = %e, "could not put the PowerDNS address list back");
    }
    let _ = exec::run("systemctl", ["restart", "pdns.service"]).await;
}

#[cfg(not(unix))]
async fn keep_pdns_addresses(_interfaces: &[(String, String)]) {}

fn validate_fqdn(s: &str) -> AgentResult<()> {
    if s.len() > 253 {
        return Err(AgentError::Invalid("hostname too long".into()));
    }
    if !s.contains('.') {
        return Err(AgentError::Invalid(
            "hostname must contain a dot (FQDN required)".into(),
        ));
    }
    if s.parse::<std::net::IpAddr>().is_ok() {
        return Err(AgentError::Invalid(
            "hostname must not be an IP literal — Postfix rejects numeric myhostname".into(),
        ));
    }
    let ok = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !ok {
        return Err(AgentError::Invalid(
            "hostname contains invalid characters".into(),
        ));
    }
    let label_ok =
        |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-');
    if !s.split('.').all(label_ok) {
        return Err(AgentError::Invalid(
            "hostname has an empty label, or one that starts or ends with a hyphen".into(),
        ));
    }
    Ok(())
}

async fn system_mail_host() -> String {
    if let Ok(out) = Command::new("hostname")
        .args(["-f"])
        .stdin(Stdio::null())
        .output()
        .await
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty()
                && s.contains('.')
                && s.parse::<std::net::IpAddr>().is_err()
            {
                return s;
            }
        }
    }
    "vps-panel.local".to_string()
}

pub(crate) async fn current_panel_host() -> String {
    tokio::fs::read_to_string(ENV_PATH)
        .await
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("PANEL_HOST="))
        .map(|v| v.trim().to_lowercase())
        .unwrap_or_default()
}

async fn rewrite_env(panel_host: &str, cookie_secure: &str) -> AgentResult<String> {
    let raw = tokio::fs::read_to_string(ENV_PATH).await?;
    let mut saw_host = false;
    let mut saw_secure = false;
    let mut out = String::with_capacity(raw.len() + 64);
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("PANEL_HOST=") {
            let _ = rest;
            out.push_str(&format!("PANEL_HOST={panel_host}\n"));
            saw_host = true;
        } else if let Some(rest) = line.strip_prefix("COOKIE_SECURE=") {
            let _ = rest;
            out.push_str(&format!("COOKIE_SECURE={cookie_secure}\n"));
            saw_secure = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !saw_host {
        out.push_str(&format!("PANEL_HOST={panel_host}\n"));
    }
    if !saw_secure {
        out.push_str(&format!("COOKIE_SECURE={cookie_secure}\n"));
    }
    Ok(out)
}

fn replace_postmaster(content: &str, host: &str) -> String {
    let mut out = String::with_capacity(content.len());
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("postmaster_address") {
            let leading = &line[..line.len() - trimmed.len()];
            out.push_str(&format!(
                "{leading}postmaster_address = postmaster@{host}\n"
            ));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn render_panel_vhost(
    server_name: &str,
    default_server: bool,
    cert: Option<(&str, &str)>,
) -> AgentResult<String> {
    let public_locations = panel_public_locations();
    PanelVhostTemplate {
        server_name,
        default_server,
        ssl_enabled: cert.is_some(),
        cert_path: cert.map_or("", |c| c.0),
        key_path: cert.map_or("", |c| c.1),
        acme_webroot: ACME_WEBROOT,
        peer_location: &public_locations,
    }
    .render()
    .map_err(|e| AgentError::Other(anyhow::anyhow!("panel vhost render: {e}")))
}

async fn other_default_server() -> bool {
    let panel = std::path::Path::new(NGINX_VHOST);
    let Ok(mut rd) = tokio::fs::read_dir("/etc/nginx/sites-enabled").await else {
        return false;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        let target = tokio::fs::canonicalize(&path).await.unwrap_or_else(|_| path.clone());
        if target == panel || path.file_name() == panel.file_name() {
            continue;
        }
        let Ok(body) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        if body.lines().map(str::trim_start).any(|l| {
            l.starts_with("listen") && l.contains("default_server") && !l.contains("443")
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn repo_dir() -> String {
    std::env::var("REPO_DIR").unwrap_or_else(|_| "/root/vps-panel-src".to_string())
}

#[derive(Serialize)]
pub struct UpdateCheck {
    pub up_to_date: bool,
    pub behind: u32,
    pub ahead: u32,
    pub current_commit: String,
    pub target_commit: String,
    pub repo_dir: String,
    pub fetch_error: Option<String>,
}

pub async fn update_check() -> AgentResult<Json<UpdateCheck>> {
    let dir = repo_dir();

    let fetch_err = fetch_error(&dir).await;

    let installed = installed_commit().await.unwrap_or_else(|| "HEAD".to_string());
    let current = git_rev_parse(&dir, &["--short", &installed]).await.unwrap_or_default();
    let target = git_rev_parse(&dir, &["--short", "@{u}"]).await.unwrap_or_default();

    let (ahead, behind) = commits_to_install(&dir, &installed).await;

    Ok(Json(UpdateCheck {
        up_to_date: behind == 0 && fetch_err.is_none(),
        behind,
        ahead,
        current_commit: current,
        target_commit: target,
        repo_dir: dir,
        fetch_error: fetch_err,
    }))
}

const INSTALLED_COMMIT: &str = "/etc/vps-panel/installed-commit";
const PENDING_COMMIT: &str = "/etc/vps-panel/installed-commit.pending";
const FAILED_UPDATE: &str = "/etc/vps-panel/failed-update";
const FAILED_BUILD_TRIES: u32 = 3;

fn full_commit(text: &str) -> Option<&str> {
    let commit = text.trim();
    (matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())).then_some(commit)
}

pub(crate) async fn installed_commit() -> Option<String> {
    let recorded = tokio::fs::read_to_string(INSTALLED_COMMIT).await.ok()?;
    let commit = full_commit(&recorded)?;
    let dir = repo_dir();
    exec::run("git", ["-C", dir.as_str(), "cat-file", "-e", &format!("{commit}^{{commit}}")])
        .await
        .ok()?;
    Some(commit.to_string())
}

async fn record_installed_commit(commit: &str) {
    let line = format!("{commit}\n");
    if let Err(e) = fs_atomic::write(std::path::Path::new(INSTALLED_COMMIT), line.as_bytes(), 0o644).await {
        tracing::warn!(error = %e, "could not record the installed commit");
    }
}

async fn settle_pending_update() {
    let Ok(pending) = tokio::fs::read_to_string(PENDING_COMMIT).await else {
        return;
    };
    let Some(commit) = full_commit(&pending) else {
        return;
    };
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    if !systemd_is("is-active", "vps-panel.service").await {
        return;
    }
    record_installed_commit(commit).await;
    let _ = tokio::fs::remove_file(PENDING_COMMIT).await;
    let _ = tokio::fs::remove_file(FAILED_UPDATE).await;
}

fn failed_update_hold(record: &str, target: &str) -> Option<&'static str> {
    let mut fields = record.split_whitespace();
    let (commit, kind) = (fields.next()?, fields.next()?);
    let tries: u32 = fields.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    if commit != target {
        return None;
    }
    match kind {
        "restart" => Some(
            "Not updated: the new version did not stay running last time, so the previous one was put back. \
             Press Update to try it again, or wait for the next version.",
        ),
        _ if tries >= FAILED_BUILD_TRIES => Some(
            "Not updated: the new version could not be installed the last times it was tried. \
             Press Update to try it again, or wait for the next version.",
        ),
        _ => None,
    }
}

async fn commits_to_install(dir: &str, installed: &str) -> (u32, u32) {
    let ahead = git_count(dir, "@{u}..HEAD").await.unwrap_or(0);
    let behind = git_count(dir, &format!("{installed}..@{{u}}")).await.unwrap_or(0);
    (ahead, behind)
}

async fn git_count(dir: &str, range: &str) -> Option<u32> {
    let out = Command::new("git")
        .args(["-C", dir, "rev-list", "--count", range])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

async fn git_rev_parse(dir: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(["-C", dir, "rev-parse"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

const PANEL_DEPLOY_KEY: &str = "github_vps_panel";
const ROOT_SSH_CONFIG: &str = "/root/.ssh/config";

async fn fetch_error(dir: &str) -> Option<String> {
    let text = match exec::run("git", ["-C", dir, "fetch", "--quiet"]).await {
        Ok(_) => return None,
        Err(AgentError::Subprocess { stderr, .. }) => stderr.trim().to_string(),
        Err(e) => e.to_string(),
    };
    Some(match source_access_hint(dir, &text).await {
        Some(hint) => format!("{text}\n\n{hint}"),
        None => text,
    })
}

async fn source_access_hint(dir: &str, output: &str) -> Option<String> {
    let origin = exec::run("git", ["-C", dir, "remote", "get-url", "origin"]).await.ok()?;
    let ssh_config = tokio::fs::read_to_string(ROOT_SSH_CONFIG).await.unwrap_or_default();
    publickey_hint(dir, origin.stdout.trim(), &ssh_config, output)
}

fn publickey_hint(dir: &str, origin: &str, ssh_config: &str, output: &str) -> Option<String> {
    if !output.to_lowercase().contains("permission denied (publickey)") {
        return None;
    }
    let SshRemote { user, host, path } = ssh_remote(origin)?;
    let repo = path.strip_suffix(".git").unwrap_or(path);
    let blocks = host_blocks(ssh_config);
    let own = blocks.iter().find(|b| b.is_named(host));
    if own.is_some() || !host.contains('.') {
        let server = own.and_then(|b| b.host_name.as_deref()).unwrap_or("the remote");
        let (key, public) = match own.and_then(|b| b.identity_file.as_deref()) {
            Some(k) => (format!(" ({k})"), format!(" ({k}.pub)")),
            None => (String::new(), String::new()),
        };
        return Some(format!(
            "What this usually means: origin goes through the SSH Host alias {host}, and \
             {server} refused the key behind it{key}: that key is not authorized on {repo}. \
             Add its public key{public} to the repository as a deploy key (read access is \
             enough), or to an account that can read the repository, then try again. To test \
             the key:\n\nssh -T {user}@{host}"
        ));
    }
    let set_url =
        |alias: &str| format!("git -C {dir} remote set-url origin {user}@{alias}:{path}");
    let candidates: Vec<&HostBlock> = blocks
        .iter()
        .filter(|b| b.reaches(host) && b.alias().is_some())
        .collect();
    let deploy_key = candidates
        .iter()
        .find(|b| b.alias() == Some(PANEL_DEPLOY_KEY) || b.key_name() == Some(PANEL_DEPLOY_KEY))
        .or(match candidates.as_slice() {
            [only] => Some(only),
            _ => None,
        });
    let fix = match (deploy_key.and_then(|b| b.alias()), candidates.as_slice()) {
        (Some(alias), _) => format!(
            "The panel's deploy key has the Host alias {alias} in {ROOT_SSH_CONFIG}. Point origin \
             at it, then try again:\n\n{}",
            set_url(alias)
        ),
        (None, []) => format!(
            "No Host block in {ROOT_SSH_CONFIG} leads to {host}. Add one for the panel's deploy \
             key, /root/.ssh/{PANEL_DEPLOY_KEY} (FIRST_INSTALL.md, Installing from a private \
             fork), and point \
             origin at it, then try again:\n\n\
             printf '%s\\n' 'Host {PANEL_DEPLOY_KEY}' '  HostName {host}' '  User git' \
             '  IdentityFile ~/.ssh/{PANEL_DEPLOY_KEY}' '  IdentitiesOnly yes' \
             >> {ROOT_SSH_CONFIG}\n{}",
            set_url(PANEL_DEPLOY_KEY)
        ),
        (None, several) => format!(
            "Point origin at the Host alias whose key can read {repo}, one of {} in \
             {ROOT_SSH_CONFIG}, then try again:\n\n{}",
            several.iter().filter_map(|b| b.alias()).collect::<Vec<_>>().join(", "),
            set_url("<alias>")
        ),
    };
    Some(format!(
        "What this usually means: origin ({origin}) names the host {host} itself, not an SSH \
         Host alias. The panel runs git with its own GIT_SSH_COMMAND, so ssh offers only the \
         keys it finds on its own: default-named ones (/root/.ssh/id_ed25519, id_rsa, ...) and \
         the IdentityFile of a Host block in {ROOT_SSH_CONFIG} whose name matches the host. A \
         core.sshCommand set in the clone is ignored, so a key named only there is never \
         offered. {fix}"
    ))
}

struct SshRemote<'a> {
    user: &'a str,
    host: &'a str,
    path: &'a str,
}

fn ssh_remote(url: &str) -> Option<SshRemote<'_>> {
    let (authority, path) = match url.strip_prefix("ssh://") {
        Some(rest) => {
            let (authority, path) = rest.split_once('/')?;
            (authority.split_once(':').map_or(authority, |(a, _)| a), path)
        }
        None if url.contains("://") => return None,
        None => url.split_once(':').filter(|(a, _)| !a.contains('/'))?,
    };
    let (user, host) = authority.rsplit_once('@').unwrap_or(("git", authority));
    (!host.is_empty() && !path.is_empty()).then_some(SshRemote { user, host, path })
}

#[derive(Default)]
struct HostBlock {
    names: Vec<String>,
    host_name: Option<String>,
    identity_file: Option<String>,
}

impl HostBlock {
    fn alias(&self) -> Option<&str> {
        self.names.iter().map(String::as_str).find(|n| !n.contains(['*', '?', '!']))
    }

    fn is_named(&self, host: &str) -> bool {
        self.names.iter().any(|n| n.eq_ignore_ascii_case(host))
    }

    fn reaches(&self, host: &str) -> bool {
        self.host_name.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(host))
    }

    fn key_name(&self) -> Option<&str> {
        self.identity_file.as_deref().and_then(|f| f.rsplit('/').next())
    }
}

fn host_blocks(ssh_config: &str) -> Vec<HostBlock> {
    let mut blocks = Vec::new();
    let mut current: Option<HostBlock> = None;
    for line in ssh_config.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
        let (key, rest) = line.split_at(split);
        let rest = rest.trim_start();
        let value = rest.strip_prefix('=').unwrap_or(rest).trim().trim_matches('"');
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                blocks.extend(current.take());
                let names = value.split_whitespace().map(|n| n.trim_matches('"').to_string());
                current = Some(HostBlock { names: names.collect(), ..HostBlock::default() });
            }
            "match" => blocks.extend(current.take()),
            "hostname" => {
                if let Some(b) = current.as_mut() {
                    b.host_name.get_or_insert_with(|| value.to_string());
                }
            }
            "identityfile" => {
                if let Some(b) = current.as_mut() {
                    b.identity_file.get_or_insert_with(|| value.to_string());
                }
            }
            _ => {}
        }
    }
    blocks.extend(current);
    blocks
}

const SELF_UPDATE_UNIT: &str = "vps-panel-self-update";
const SELF_UPDATE_LOG: &str = "/var/log/vps-panel/self-update.log";
const SELF_UPDATE_EXIT: &str = "/var/lib/vps-panel/self-update.exit";
const SELF_UPDATE_LOG_TAIL_BYTES: usize = 200_000;

async fn self_update_exit_code() -> Option<i32> {
    tokio::fs::read_to_string(SELF_UPDATE_EXIT)
        .await
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

pub(crate) async fn self_update_unit_active() -> bool {
    exec::run(
        "systemctl",
        ["is-active", "--quiet", &format!("{SELF_UPDATE_UNIT}.service")],
    )
    .await
    .is_ok()
}

async fn pump_update_log(offset: u64, partial: &mut String, task: &TaskHandle) -> u64 {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(SELF_UPDATE_LOG).await else {
        return offset;
    };
    if file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return offset;
    }
    let mut buf = Vec::new();
    let Ok(n) = file.read_to_end(&mut buf).await else {
        return offset;
    };
    partial.push_str(&String::from_utf8_lossy(&buf));
    while let Some(pos) = partial.find('\n') {
        let line: String = partial.drain(..=pos).collect();
        task.log(line.trim_end_matches(['\n', '\r']).to_string());
    }
    offset + n as u64
}

pub async fn finalize_self_update(state: AppState) {
    tokio::spawn(settle_pending_update());
    let ids = state.tasks.unfinished_self_updates();
    if ids.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    let code = loop {
        if let Some(code) = self_update_exit_code().await {
            break Some(code);
        }
        if !self_update_unit_active().await {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            break self_update_exit_code().await;
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    };
    let log = tokio::fs::read_to_string(SELF_UPDATE_LOG).await.ok();
    let (success, verdict) = match (code, &log) {
        (Some(0), _) => (true, "update.sh finished successfully (exit 0)".to_string()),
        (Some(c), _) => (false, format!("update.sh failed with exit code {c}")),
        (None, None) => (true, "completed via agent restart (no update log from this run)".to_string()),
        (None, Some(_)) => (
            false,
            "update.sh left no exit code (killed, or still running after 15 minutes)".to_string(),
        ),
    };
    let mut appended = String::from("\n[the agent was restarted by update.sh]");
    if let Some(log) = log {
        let tail = if log.len() > SELF_UPDATE_LOG_TAIL_BYTES {
            let mut cut = log.len() - SELF_UPDATE_LOG_TAIL_BYTES;
            while !log.is_char_boundary(cut) {
                cut += 1;
            }
            format!("[... earlier output in {SELF_UPDATE_LOG}]\n{}", &log[cut..])
        } else {
            log
        };
        appended.push_str(&format!("\n--- update.sh output ({SELF_UPDATE_LOG}) ---\n{tail}"));
    }
    appended.push_str(&format!("\n{verdict}"));
    if !success {
        if let Some(id) = ids.first() {
            crate::notify::self_update_failed(&state.panel_db, id, &appended);
        }
    }
    for id in ids {
        state.tasks.finalize_persisted(&id, success, &appended);
    }
    tracing::info!(success, "settled self-update task after agent restart");
}

pub async fn self_update(State(state): State<AppState>) -> AgentResult<Json<TaskAccepted>> {
    let task_id = start_self_update(&state, None).await?;
    Ok(Json(TaskAccepted { task_id }))
}

async fn start_self_update(state: &AppState, reason: Option<&str>) -> AgentResult<String> {
    let running = state.tasks.live_kinds();
    if !running.is_empty() {
        return Err(AgentError::Conflict(format!(
            "wait for the running tasks to finish before updating the panel: {}",
            running.join(", ")
        )));
    }
    if self_update_unit_active().await {
        return Err(AgentError::Conflict("a panel update is already running".into()));
    }
    let dir = repo_dir();
    let task = state.tasks.create("system:self-update");
    let task_id = task.id.clone();

    let reason = reason.map(str::to_string);
    tokio::spawn(async move {
        task.start();
        if let Some(reason) = reason {
            task.log(reason);
        }
        task.log(format!("source: {dir}"));

        let mut output = String::new();
        let mut log_line = |line: &str| {
            task.log(line.to_string());
            output.push_str(line);
            output.push('\n');
        };
        if installed_commit().await.is_none() {
            if let Some(head) = git_rev_parse(&dir, &["HEAD"]).await {
                record_installed_commit(&head).await;
            }
        }
        task.log("$ git fetch".to_string());
        let _ = exec::run_streaming("git", ["-C", dir.as_str(), "fetch"], &mut log_line).await;

        task.log("$ git pull --ff-only".to_string());
        let res = exec::run_streaming(
            "git",
            ["-C", dir.as_str(), "pull", "--ff-only"],
            &mut log_line,
        )
        .await;
        let failed = match res {
            Ok(0) => None,
            Ok(code) => Some(format!("git pull exited with code {code}")),
            Err(e) => Some(format!("git pull error: {e}")),
        };
        if let Some(failed) = failed {
            task.log(failed);
            if let Some(hint) = source_access_hint(&dir, &output).await {
                task.log(format!("\n{hint}"));
            }
            task.finish(false);
            return;
        }

        let script = format!("{dir}/scripts/update.sh");
        let _ = tokio::fs::remove_file(SELF_UPDATE_EXIT).await;
        let _ = fs_atomic::ensure_dir(std::path::Path::new("/var/log/vps-panel"), 0o755).await;
        if let Err(e) = tokio::fs::write(SELF_UPDATE_LOG, b"").await {
            task.log(format!("could not reset {SELF_UPDATE_LOG}: {e}"));
            task.finish(false);
            return;
        }
        task.log(format!(
            "$ bash {script}   (systemd unit {SELF_UPDATE_UNIT}, full output in {SELF_UPDATE_LOG})"
        ));
        task.log(
            "(the agent and panel restart near the end; the log stream cuts off then. \
             Refresh after ~30s: this task is completed with update.sh's real result)"
                .to_string(),
        );
        let unit_arg = format!("--unit={SELF_UPDATE_UNIT}");
        let out_arg = format!("--property=StandardOutput=append:{SELF_UPDATE_LOG}");
        let err_arg = format!("--property=StandardError=append:{SELF_UPDATE_LOG}");
        let started = exec::run(
            "systemd-run",
            [
                unit_arg.as_str(),
                "--collect",
                "--property=EnvironmentFile=/etc/vps-panel/.env",
                "--property=OOMPolicy=continue",
                "--setenv=HOME=/root",
                out_arg.as_str(),
                err_arg.as_str(),
                "/bin/bash",
                "-c",
                r#"bash "$1"; echo $? > "$2""#,
                SELF_UPDATE_UNIT,
                script.as_str(),
                SELF_UPDATE_EXIT,
            ],
        )
        .await;
        if let Err(e) = started {
            task.log(format!("could not start update.sh: {e}"));
            task.finish(false);
            return;
        }

        let mut offset = 0u64;
        let mut partial = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60 * 60);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            offset = pump_update_log(offset, &mut partial, &task).await;
            let code = match self_update_exit_code().await {
                Some(code) => Some(code),
                None if !self_update_unit_active().await => {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    pump_update_log(offset, &mut partial, &task).await;
                    Some(self_update_exit_code().await.unwrap_or(-1))
                }
                None => None,
            };
            match code {
                Some(0) => {
                    task.log("update.sh finished; panel restarting".to_string());
                    task.finish(true);
                    return;
                }
                Some(-1) => {
                    task.log("update.sh stopped without an exit code".to_string());
                    task.finish(false);
                    return;
                }
                Some(c) => {
                    task.log(format!(
                        "update.sh failed with exit code {c}. The running panel was not replaced \
                         unless the log above shows the swap step"
                    ));
                    task.finish(false);
                    return;
                }
                None if tokio::time::Instant::now() >= deadline => {
                    task.log(format!(
                        "update.sh is still running after an hour; see {SELF_UPDATE_LOG}"
                    ));
                    task.finish(false);
                    return;
                }
                None => {}
            }
        }
    });

    Ok(task_id)
}

pub const AUTO_UPDATE_KEY: &str = "panel.auto_update";
pub const AUTO_UPDATE_CHECKED_AT_KEY: &str = "panel.auto_update.checked_at";
pub const AUTO_UPDATE_RESULT_KEY: &str = "panel.auto_update.result";
pub const AUTO_UPDATE_TASK_KEY: &str = "panel.auto_update.task";
const AUTO_UPDATE_INTERVAL_SECS: i64 = 24 * 60 * 60;
const AUTO_UPDATE_FIRST_DELAY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const AUTO_UPDATE_POLL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
const PDNS_CHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

fn commits(n: u32) -> String {
    if n == 1 { "1 new commit".to_string() } else { format!("{n} new commits") }
}

fn auto_update_enabled(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

fn auto_update_due(now: i64, checked_at: Option<i64>) -> bool {
    match checked_at {
        Some(at) if at <= now => now - at >= AUTO_UPDATE_INTERVAL_SECS,
        _ => true,
    }
}

#[derive(Debug, PartialEq)]
enum AutoUpdatePlan {
    Install,
    Skip(String),
}

fn auto_update_plan(fetch_error: Option<&str>, ahead: u32, behind: u32) -> AutoUpdatePlan {
    if let Some(err) = fetch_error {
        let first = err.lines().next().unwrap_or("").trim();
        return AutoUpdatePlan::Skip(format!("Could not check for an update: {first}"));
    }
    match (ahead, behind) {
        (_, 0) => AutoUpdatePlan::Skip("Up to date.".to_string()),
        (0, _) => AutoUpdatePlan::Install,
        (a, b) => AutoUpdatePlan::Skip(format!(
            "Not updated: this server's copy has {a} local commit(s) the update does not have \
             ({}). Update it by hand.",
            commits(b)
        )),
    }
}

fn read_setting(state: &AppState, key: &str) -> Option<String> {
    state
        .panel_db
        .with(|c| c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)))
        .ok()
}

fn write_setting(state: &AppState, key: &str, value: &str) {
    let res = state.panel_db.with(|c| {
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )
    });
    if let Err(e) = res {
        tracing::warn!(error = %e, key, "could not save the auto-update state");
    }
}

pub async fn auto_update_loop(state: AppState) {
    let config_host = state.config.panel_host.clone();
    tokio::spawn(async move {
        tokio::time::sleep(PDNS_CHECK_DELAY).await;
        let facts = crate::server_ip::ipv4_facts(&config_host).await;
        keep_pdns_addresses(&facts.interfaces).await;
    });
    tokio::time::sleep(AUTO_UPDATE_FIRST_DELAY).await;
    loop {
        auto_update_tick(&state).await;
        tokio::time::sleep(AUTO_UPDATE_POLL).await;
    }
}

async fn auto_update_tick(state: &AppState) {
    if !auto_update_enabled(read_setting(state, AUTO_UPDATE_KEY).as_deref()) {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let checked_at = read_setting(state, AUTO_UPDATE_CHECKED_AT_KEY).and_then(|v| v.parse().ok());
    if !auto_update_due(now, checked_at) {
        return;
    }
    if !state.tasks.live_kinds().is_empty() || self_update_unit_active().await {
        return;
    }
    write_setting(state, AUTO_UPDATE_CHECKED_AT_KEY, &now.to_string());
    let dir = repo_dir();
    let fetch_err = fetch_error(&dir).await;
    let installed = installed_commit().await.unwrap_or_else(|| "HEAD".to_string());
    let (ahead, behind) = commits_to_install(&dir, &installed).await;
    let target = git_rev_parse(&dir, &["@{u}"]).await.unwrap_or_default();
    let failed = tokio::fs::read_to_string(FAILED_UPDATE).await.unwrap_or_default();
    let mut plan = auto_update_plan(fetch_err.as_deref(), ahead, behind);
    if let (AutoUpdatePlan::Install, Some(why)) = (&plan, failed_update_hold(&failed, &target)) {
        plan = AutoUpdatePlan::Skip(why.to_string());
    }
    let mut task_id = String::new();
    let result = match plan {
        AutoUpdatePlan::Skip(why) => why,
        AutoUpdatePlan::Install => {
            let reason = format!(
                "started by the daily automatic panel update ({}); turn it off in Settings > Panel",
                commits(behind)
            );
            match start_self_update(state, Some(&reason)).await {
                Ok(id) => {
                    task_id = id;
                    format!("Update found ({}), installing it.", commits(behind))
                }
                Err(e) => format!("Update found but not started: {e}"),
            }
        }
    };
    tracing::info!(%result, "daily panel auto-update check");
    write_setting(state, AUTO_UPDATE_RESULT_KEY, &result);
    write_setting(state, AUTO_UPDATE_TASK_KEY, &task_id);
}

#[derive(Deserialize)]
pub struct SetRootPasswordReq {
    pub password: String,
}

#[derive(Serialize)]
pub struct OkResp {
    pub ok: bool,
}

pub async fn set_root_password(
    Json(req): Json<SetRootPasswordReq>,
) -> AgentResult<Json<OkResp>> {
    if req.password.len() < 12 {
        return Err(AgentError::Invalid(
            "password must be at least 12 characters".into(),
        ));
    }
    if req.password.contains('\n') || req.password.contains('\r') {
        return Err(AgentError::Invalid(
            "password must not contain newlines".into(),
        ));
    }
    let input = format!("root:{}\n", req.password);
    exec::run_with_input("chpasswd", Vec::<&str>::new(), &input).await?;
    Ok(Json(OkResp { ok: true }))
}

pub async fn apt_upgrade(State(state): State<AppState>) -> AgentResult<Json<TaskAccepted>> {
    let task = state.tasks.create("system:apt-upgrade");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        task.log("starting apt-get update".to_string());

        let envs = [
            ("DEBIAN_FRONTEND", "noninteractive"),
            ("NEEDRESTART_MODE", "a"),
            ("APT_LISTCHANGES_FRONTEND", "none"),
        ];

        for (label, args) in [
            ("apt-get update", vec!["update", "-q"]),
            (
                "apt-get upgrade",
                vec![
                    "upgrade",
                    "-y",
                    "-q",
                    "-o",
                    "Dpkg::Options::=--force-confdef",
                    "-o",
                    "Dpkg::Options::=--force-confold",
                ],
            ),
        ] {
            task.log(format!("$ apt-get {}", args.join(" ")));
            let res = exec::run_streaming_envs(
                "apt-get",
                args.iter().copied(),
                envs.iter().copied(),
                |line: &str| task.log(line.to_string()),
            )
            .await;
            match res {
                Ok(0) => {}
                Ok(code) => {
                    task.log(format!("{label} exited with code {code}"));
                    task.finish(false);
                    return;
                }
                Err(e) => {
                    task.log(format!("{label} error: {e}"));
                    task.finish(false);
                    return;
                }
            }
        }

        task.log("system upgrade completed".to_string());
        task.finish(true);
    });

    Ok(Json(TaskAccepted { task_id }))
}

#[derive(Serialize)]
pub struct SystemUser {
    pub name: String,
    pub uid: u32,
    pub home: String,
    pub shell: String,
    pub is_human: bool,
    pub sudo: bool,
    pub reserved: bool,
}

pub async fn list_system_users() -> AgentResult<Json<Vec<SystemUser>>> {
    const BLOCK_NAMES: &[&str] = &[
        "nobody",
        "messagebus",
        "sshd",
        "_apt",
    ];
    let body = tokio::fs::read_to_string("/etc/passwd")
        .await
        .map_err(AgentError::Io)?;
    let sudo_members = read_group_members("sudo").await;
    let mut users: Vec<SystemUser> = body
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() < 7 {
                return None;
            }
            let name = parts[0];
            let uid: u32 = parts[2].parse().ok()?;
            let home = parts[5];
            let shell = parts[6];
            if name.is_empty() {
                return None;
            }
            if uid != 0 && uid < 33 {
                return None;
            }
            if BLOCK_NAMES.contains(&name) {
                return None;
            }
            if name.starts_with("systemd-") {
                return None;
            }
            let is_human = uid == 0 || uid >= 1000;
            let sudo = sudo_members.iter().any(|m| m == name);
            Some(SystemUser {
                name: name.to_string(),
                uid,
                home: home.to_string(),
                shell: shell.to_string(),
                is_human,
                sudo,
                reserved: RESERVED_SYSTEM_USERS.contains(&name),
            })
        })
        .collect();

    users.sort_by(|a, b| {
        if a.name == "root" && b.name != "root" {
            std::cmp::Ordering::Less
        } else if b.name == "root" && a.name != "root" {
            std::cmp::Ordering::Greater
        } else {
            a.name.cmp(&b.name)
        }
    });
    users.dedup_by(|a, b| a.name == b.name);

    Ok(Json(users))
}

async fn read_group_members(group_name: &str) -> Vec<String> {
    let body = match tokio::fs::read_to_string("/etc/group").await {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    for line in body.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        if parts[0] != group_name {
            continue;
        }
        return parts[3]
            .split(',')
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect();
    }
    Vec::new()
}

#[derive(Deserialize)]
pub struct CreateSystemUserReq {
    pub name: String,
    pub password: String,
    #[serde(default)]
    pub sudo: bool,
    #[serde(default)]
    pub shell: Option<String>,
}

#[derive(Serialize)]
pub struct CreateSystemUserResp {
    pub name: String,
    pub uid: u32,
    pub home: String,
}

pub(crate) const RESERVED_SYSTEM_USERS: &[&str] = &[
    "root",
    "daemon",
    "bin",
    "sys",
    "sync",
    "games",
    "man",
    "lp",
    "mail",
    "news",
    "uucp",
    "proxy",
    "www-data",
    "backup",
    "list",
    "irc",
    "gnats",
    "nobody",
    "_apt",
    "systemd-network",
    "systemd-resolve",
    "systemd-timesync",
    "messagebus",
    "sshd",
    "syslog",
    "uuidd",
    "tcpdump",
    "tss",
    "landscape",
    "fwupd-refresh",
    "pollinate",
    "ubuntu",
    "mysql",
    "mariadb",
    "postgres",
    "redis",
    "pdns",
    "rspamd",
    "dovecot",
    "dovenull",
    "postfix",
    "_rspamd",
    "vps-panel",
    "vmail",
    "apps",
];

pub(crate) const ALLOWED_SHELLS: &[&str] = &[
    "/bin/bash",
    "/bin/sh",
    "/bin/zsh",
    "/usr/bin/bash",
    "/usr/bin/zsh",
    "/usr/bin/fish",
    "/usr/sbin/nologin",
    "/bin/false",
];

pub(crate) fn is_safe_unix_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !(first.is_ascii_lowercase() || first == '_') {
        return false;
    }
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    rest_ok
}

pub async fn create_system_user(
    Json(req): Json<CreateSystemUserReq>,
) -> AgentResult<Json<CreateSystemUserResp>> {
    let name = req.name.trim().to_lowercase();
    if !is_safe_unix_name(&name) {
        return Err(AgentError::Invalid(
            "username must start with a-z or _, contain only a-z, 0-9, _ or -, max 32 chars".into(),
        ));
    }
    if RESERVED_SYSTEM_USERS.contains(&name.as_str()) {
        return Err(AgentError::Invalid(format!(
            "'{name}' is a reserved system account — pick a different name"
        )));
    }
    if req.password.len() < 12 {
        return Err(AgentError::Invalid(
            "password must be at least 12 characters".into(),
        ));
    }
    if req.password.contains('\n') || req.password.contains('\r') {
        return Err(AgentError::Invalid(
            "password must not contain newlines".into(),
        ));
    }
    if req.password.contains(':') {
        return Err(AgentError::Invalid(
            "password must not contain a colon".into(),
        ));
    }

    let shell = req.shell.as_deref().unwrap_or("").trim();
    let shell = if shell.is_empty() { "/bin/bash" } else { shell };
    if !ALLOWED_SHELLS.contains(&shell) {
        return Err(AgentError::Invalid(format!(
            "shell '{shell}' is not in the allowed list"
        )));
    }

    let exists = Command::new("getent")
        .args(["passwd", &name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if exists {
        return Err(AgentError::Conflict(format!(
            "user '{name}' already exists"
        )));
    }

    let probe = std::path::Path::new("/home").join(format!(".vps-panel-probe-{}", std::process::id()));
    match tokio::fs::write(&probe, b"ok").await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&probe).await;
        }
        Err(e) => {
            return Err(AgentError::Other(anyhow::anyhow!(
                "/home is not writable from the agent ({e}), so the account's home \
                 directory cannot be created. Check that /home exists, is not mounted \
                 read-only and is not full. If the agent's unit file still has a \
                 ProtectHome= line (an install that was never updated), run \
                 `./scripts/update.sh` on the server: it installs the current unit, \
                 which does not restrict /home."
            )));
        }
    }

    if let Err(e) = exec::run("useradd", ["-m", "-s", shell, name.as_str()]).await {
        let _ = exec::run("userdel", ["-f", name.as_str()]).await;
        return Err(e);
    }

    let chpasswd_input = format!("{}:{}\n", name, req.password);
    if let Err(e) = exec::run_with_input("chpasswd", Vec::<&str>::new(), &chpasswd_input).await {
        let _ = exec::run("userdel", ["-r", "-f", name.as_str()]).await;
        return Err(e);
    }

    if req.sudo {
        if let Err(e) = exec::run("usermod", ["-aG", "sudo", name.as_str()]).await {
            return Err(e);
        }
    }

    let body = tokio::fs::read_to_string("/etc/passwd").await.map_err(AgentError::Io)?;
    let (uid, home) = body
        .lines()
        .find_map(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() < 7 {
                return None;
            }
            if parts[0] != name {
                return None;
            }
            let uid: u32 = parts[2].parse().ok()?;
            Some((uid, parts[5].to_string()))
        })
        .ok_or_else(|| {
            AgentError::Other(anyhow::anyhow!(
                "user '{name}' missing from /etc/passwd after useradd"
            ))
        })?;

    Ok(Json(CreateSystemUserResp {
        name,
        uid,
        home,
    }))
}

#[derive(Deserialize)]
pub struct SetSystemUserPasswordReq {
    pub password: String,
}

pub async fn set_system_user_password(
    Path(name): Path<String>,
    Json(req): Json<SetSystemUserPasswordReq>,
) -> AgentResult<Json<OkResp>> {
    let name = name.trim().to_lowercase();
    if !is_safe_unix_name(&name) {
        return Err(AgentError::Invalid("invalid username".into()));
    }
    if name == "root" {
        return Err(AgentError::Invalid(
            "use /system/root-password to change the root password".into(),
        ));
    }
    if RESERVED_SYSTEM_USERS.contains(&name.as_str()) {
        return Err(AgentError::Invalid(format!(
            "refusing to reset password of reserved system account '{name}'"
        )));
    }
    if req.password.len() < 12 {
        return Err(AgentError::Invalid(
            "password must be at least 12 characters".into(),
        ));
    }
    if req.password.contains('\n')
        || req.password.contains('\r')
        || req.password.contains(':')
    {
        return Err(AgentError::Invalid(
            "password must not contain newlines or colons".into(),
        ));
    }

    let exists = Command::new("getent")
        .args(["passwd", &name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if !exists {
        return Err(AgentError::NotFound);
    }

    let input = format!("{}:{}\n", name, req.password);
    exec::run_with_input("chpasswd", Vec::<&str>::new(), &input).await?;
    Ok(Json(OkResp { ok: true }))
}

#[derive(Deserialize, Default)]
pub struct DeleteSystemUserQuery {
    #[serde(default)]
    pub remove_home: bool,
    #[serde(default)]
    pub force: bool,
}

pub async fn delete_system_user(
    Path(name): Path<String>,
    Query(q): Query<DeleteSystemUserQuery>,
) -> AgentResult<Json<OkResp>> {
    let name = name.trim().to_lowercase();
    if !is_safe_unix_name(&name) {
        return Err(AgentError::Invalid("invalid username".into()));
    }
    if name == "root" {
        return Err(AgentError::Invalid("refusing to delete root".into()));
    }
    if RESERVED_SYSTEM_USERS.contains(&name.as_str()) {
        return Err(AgentError::Invalid(format!(
            "refusing to delete reserved system account '{name}'"
        )));
    }

    let exists = Command::new("getent")
        .args(["passwd", &name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if !exists {
        return Err(AgentError::NotFound);
    }

    if !q.force {
        if let Some(why) = crate::handlers::ssh::user_removal_lockout_reason(&name).await {
            return Err(AgentError::Conflict(why));
        }
    }

    let _ = exec::run("pkill", ["-KILL", "-u", name.as_str()]).await;

    if q.remove_home {
        exec::run("userdel", ["-r", "-f", name.as_str()]).await?;
    } else {
        exec::run("userdel", ["-f", name.as_str()]).await?;
    }
    Ok(Json(OkResp { ok: true }))
}

#[cfg(test)]
mod tests {
    use super::{
        a_record_here, addresses_on_port_53, auto_update_due, auto_update_enabled, auto_update_plan,
        dpkg_status_installed, failed_update_hold, full_commit, panel_name_ipv4,
        panel_vhost_serves_https, pdns_conf_for, publickey_hint, render_panel_vhost, validate_fqdn,
        webmail_name_warning, AutoUpdatePlan,
    };
    use crate::nginx_template::{PEER_API_LOCATION, SNAPSHOT_PULL_LOCATION, TRANSFER_PULL_LOCATION};

    #[test]
    fn auto_update_is_on_unless_switched_off() {
        assert!(auto_update_enabled(None));
        assert!(auto_update_enabled(Some("1")));
        assert!(auto_update_enabled(Some("")));
        assert!(!auto_update_enabled(Some("0")));
        assert!(!auto_update_enabled(Some(" 0 ")));
    }

    #[test]
    fn auto_update_checks_once_a_day() {
        let day = 24 * 60 * 60;
        assert!(auto_update_due(1_000_000, None));
        assert!(!auto_update_due(1_000_000, Some(1_000_000 - day + 60)));
        assert!(auto_update_due(1_000_000, Some(1_000_000 - day)));
        assert!(auto_update_due(1_000_000, Some(1_000_000 + 3600)), "a clock moved back");
    }

    #[test]
    fn auto_update_installs_only_a_plain_fast_forward() {
        assert_eq!(auto_update_plan(None, 0, 3), AutoUpdatePlan::Install);
        assert_eq!(auto_update_plan(None, 0, 0), AutoUpdatePlan::Skip("Up to date.".into()));
        assert_eq!(auto_update_plan(None, 2, 0), AutoUpdatePlan::Skip("Up to date.".into()));
        assert!(matches!(auto_update_plan(None, 1, 4), AutoUpdatePlan::Skip(s) if s.contains("by hand")));
        assert!(matches!(
            auto_update_plan(Some("fatal: unable to access\nhint"), 0, 5),
            AutoUpdatePlan::Skip(s) if s == "Could not check for an update: fatal: unable to access"
        ));
    }

    #[test]
    fn a_version_that_failed_is_not_installed_every_day() {
        let c = "a".repeat(40);
        let other = "b".repeat(40);
        assert!(failed_update_hold(&format!("{c} restart 1\n"), &c).is_some_and(|s| s.contains("put back")));
        assert!(failed_update_hold(&format!("{c} build 2"), &c).is_none(), "a build is tried again");
        assert!(failed_update_hold(&format!("{c} build 3"), &c).is_some());
        assert!(failed_update_hold(&format!("{c} restart 1"), &other).is_none(), "the next version is tried");
        assert!(failed_update_hold("", &c).is_none());
    }

    #[test]
    fn only_a_whole_commit_is_recorded() {
        let c = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(full_commit(&format!("{c}\n")), Some(c));
        assert_eq!(full_commit("0123456"), None);
        assert_eq!(full_commit("--help"), None);
        assert_eq!(full_commit(""), None);
    }

    #[test]
    fn powerdns_listens_on_every_address_of_the_server() {
        let own = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let conf = "launch=gmysql\nlocal-address=203.0.113.5,127.0.0.1,::\nlocal-port=53\n";
        assert_eq!(
            pdns_conf_for(conf, &own(&["203.0.113.5", "203.0.113.9"]), &[]).unwrap(),
            "launch=gmysql\nlocal-address=203.0.113.5,203.0.113.9,127.0.0.1,::\nlocal-address-nonexist-fail=no\nlocal-port=53\n"
        );
        let done = "local-address=203.0.113.5,127.0.0.1\nlocal-address-nonexist-fail=no\n";
        assert_eq!(pdns_conf_for(done, &own(&["203.0.113.5"]), &[]), None);
        assert_eq!(
            pdns_conf_for(done, &own(&["203.0.113.5", "10.0.0.1"]), &own(&["10.0.0.1"])),
            None,
            "another program answers there"
        );
        assert_eq!(
            pdns_conf_for(done, &own(&["203.0.113.9"]), &[]).unwrap(),
            "local-address=203.0.113.5,203.0.113.9,127.0.0.1\nlocal-address-nonexist-fail=no\n"
        );
        for by_hand in ["local-address=0.0.0.0\n", "local-address=203.0.113.5\n", "launch=gmysql\n", "local-address=0.0.0.0,127.0.0.1\n"] {
            assert_eq!(pdns_conf_for(by_hand, &own(&["203.0.113.9"]), &[]), None, "{by_hand}");
        }
    }

    #[test]
    fn the_programs_on_port_53_are_read_from_ss() {
        let ss = "udp UNCONN 0 0 127.0.0.53%lo:53 0.0.0.0:*\ntcp LISTEN 0 4096 192.168.122.1:53 0.0.0.0:*\ntcp LISTEN 0 4096 [::]:53 [::]:*\n";
        assert_eq!(addresses_on_port_53(ss), ["127.0.0.53", "192.168.122.1", "[::]"]);
    }

    fn facts(named: &[&str], interfaces: &[&str]) -> crate::server_ip::Ipv4Facts {
        crate::server_ip::Ipv4Facts {
            host: "panel.example.com".into(),
            named: named.iter().map(|s| s.to_string()).collect(),
            interfaces: interfaces.iter().map(|s| ("eth0".to_string(), s.to_string())).collect(),
            default_source: interfaces.first().map(|s| s.to_string()),
        }
    }

    #[test]
    fn a_new_panel_name_gets_the_public_address_of_this_server() {
        let nat = facts(&["203.0.113.5"], &["10.0.0.5"]);
        let unknown = facts(&[], &["10.0.0.5"]);
        assert_eq!(panel_name_ipv4(&nat, &unknown).as_deref(), Some("203.0.113.5"));
        assert_eq!(panel_name_ipv4(&unknown, &unknown), None);
        let elsewhere = facts(&["198.51.100.9"], &["10.0.0.5"]);
        assert_eq!(panel_name_ipv4(&elsewhere, &nat), None);
        assert_eq!(panel_name_ipv4(&unknown, &nat).as_deref(), Some("203.0.113.5"));
        let direct = facts(&[], &["203.0.113.7"]);
        assert_eq!(panel_name_ipv4(&nat, &direct).as_deref(), Some("203.0.113.7"));
    }

    #[test]
    fn a_name_that_already_points_at_this_server_keeps_its_address() {
        let rec = |name: &str, content: &str, disabled: bool| crate::handlers::dns::ZoneRec {
            name: name.into(),
            rtype: "A".into(),
            content: content.into(),
            disabled,
            id: 1,
        };
        let here = facts(&[], &["203.0.113.5", "203.0.113.6"]);
        let records = [
            rec("other.example.com", "203.0.113.5", false),
            rec("panel.example.com", "203.0.113.5", true),
            rec("Panel.example.com", "203.0.113.6", false),
        ];
        assert_eq!(a_record_here(&records, "panel.example.com", &here).as_deref(), Some("203.0.113.6"));
        assert_eq!(a_record_here(&records, "panel.example.com", &facts(&[], &["203.0.113.8"])), None);
    }

    #[test]
    fn webmail_on_the_old_mail_name_is_named_after_a_rename() {
        let line = webmail_name_warning(Some("old.example.com"), Some("old.example.com"), "new.example.com");
        assert!(line.is_some_and(|l| l.contains("new.example.com")));
        assert_eq!(webmail_name_warning(None, Some("old.example.com"), "new.example.com"), None);
        assert_eq!(webmail_name_warning(Some("new.example.com"), Some("old.example.com"), "new.example.com"), None);
        assert_eq!(webmail_name_warning(Some("mail.other.org"), Some("old.example.com"), "new.example.com"), None);
    }

    #[test]
    fn a_held_package_is_installed() {
        assert!(dpkg_status_installed("install ok installed"));
        assert!(dpkg_status_installed("hold ok installed"));
        for gone in ["deinstall ok config-files", "install ok half-configured", "unknown ok not-installed", ""] {
            assert!(!dpkg_status_installed(gone), "{gone:?}");
        }
    }

    #[test]
    fn the_panel_hostname_has_whole_labels() {
        for good in ["panel.example.com", "example.co.uk", "a-b.example.com", "xn--bcher-kva.example"] {
            assert!(validate_fqdn(good).is_ok(), "{good}");
        }
        let long_label = format!("{}.example.com", "a".repeat(64));
        for bad in [
            "localhost",
            "1.2.3.4",
            "panel.example.com.",
            ".example.com",
            "panel..example.com",
            "-panel.example.com",
            "panel-.example.com",
            "panel_x.example.com",
            long_label.as_str(),
        ] {
            assert!(validate_fqdn(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn panel_vhosts_carry_the_peer_location_and_upload_limits() {
        for cert in [None, Some(("/c", "/k"))] {
            let body = render_panel_vhost("p.example.com", true, cert).unwrap();
            let ssl = cert.is_some();
            assert!(body.contains(PEER_API_LOCATION), "ssl={ssl}");
            assert_eq!(body.matches("location ^~ /api/peer/").count(), 1, "ssl={ssl}");
            assert!(body.contains(SNAPSHOT_PULL_LOCATION), "ssl={ssl}");
            assert_eq!(body.matches("location ^~ /api/snapshot-pull/").count(), 1, "ssl={ssl}");
            assert!(body.contains(TRANSFER_PULL_LOCATION), "ssl={ssl}");
            assert_eq!(body.matches("location ^~ /api/transfer-pull/").count(), 1, "ssl={ssl}");
            assert_eq!(body.matches("proxy_pass http://127.0.0.1:10000;").count(), 5, "ssl={ssl}");
            assert_eq!(body.matches("location = /api/files/upload {").count(), 1, "ssl={ssl}");
            assert_eq!(body.matches("client_max_body_size 5g;").count(), 1, "ssl={ssl}");
            assert_eq!(body.matches("proxy_request_buffering off;").count(), 1, "ssl={ssl}");
            assert_eq!(body.matches("client_max_body_size 25m;").count(), if ssl { 2 } else { 1 }, "ssl={ssl}");
            assert_eq!(body.matches("listen 80 default_server;").count(), 1, "ssl={ssl}");
            assert!(body.starts_with("# vps-panel-host:p.example.com\n"), "ssl={ssl}");
        }
        let not_default = render_panel_vhost("p.example.com", false, None).unwrap();
        assert!(not_default.contains("listen 80;") && !not_default.contains("default_server"));
    }

    #[test]
    fn recognises_the_panel_vhost_that_is_on_https_for_a_name() {
        let https = render_panel_vhost("p.example.com", true, Some(("/c", "/k"))).unwrap();
        assert!(panel_vhost_serves_https(&https, "p.example.com"));
        assert!(!panel_vhost_serves_https(&https, "new.example.com"));
        assert!(!panel_vhost_serves_https(&https, "example.com"));
        let http = render_panel_vhost("p.example.com", true, None).unwrap();
        assert!(!panel_vhost_serves_https(&http, "p.example.com"));
        let ip_only = render_panel_vhost("_", true, None).unwrap();
        assert!(!panel_vhost_serves_https(&ip_only, ""));
        assert!(!panel_vhost_serves_https("", "p.example.com"));
    }

    #[test]
    fn the_https_panel_vhost_answers_acme_challenges_on_port_80() {
        let body = render_panel_vhost("p.example.com", true, Some(("/c", "/k"))).unwrap();
        let (port_80, port_443) = body.split_once("listen 443 ssl http2;").unwrap();
        assert!(port_80.contains("location ^~ /.well-known/acme-challenge/ {"));
        assert!(port_80.contains("return 301 https://p.example.com$request_uri;"));
        assert!(!port_80.contains("proxy_pass"));
        assert!(port_443.contains("ssl_certificate /c;") && port_443.contains("ssl_certificate_key /k;"));
        assert!(!port_443.contains("acme-challenge"));
    }

    const REFUSED: &str = "git@github.com: Permission denied (publickey).\n\
                           fatal: Could not read from remote repository.\n";
    const ROOT_CONFIG: &str = "Host github_example_web\n  HostName github.com\n  User git\n  \
                               IdentityFile ~/.ssh/github_example_web\n  IdentitiesOnly yes\n\n\
                               Host github_vps_panel\n  HostName github.com\n  User git\n  \
                               IdentityFile ~/.ssh/github_vps_panel\n  IdentitiesOnly yes\n";

    #[test]
    fn a_plain_host_origin_is_pointed_at_the_deploy_keys_alias() {
        let origin = "git@github.com:Meliorate-agency/vps-panel.git";
        let hint = publickey_hint("/root/vps-panel-src", origin, ROOT_CONFIG, REFUSED).unwrap();
        assert!(hint.contains("core.sshCommand set in the clone is ignored"), "{hint}");
        assert!(hint.contains("default-named ones"), "{hint}");
        assert!(
            hint.ends_with(
                "\n\ngit -C /root/vps-panel-src remote set-url origin \
                 git@github_vps_panel:Meliorate-agency/vps-panel.git"
            ),
            "{hint}"
        );
    }

    #[test]
    fn the_one_block_for_the_host_is_the_deploy_key() {
        let config = "Host=panel \"gh-*\"\n  hostname = GitHub.com\n  \
                      IdentityFile \"/root/.ssh/k\"\nMatch exec true\n  HostName gitlab.com\n\
                      Host lab\n  HostName gitlab.com\n";
        let origin = "ssh://deploy@github.com:22/owner/repo.git";
        let output = "PERMISSION DENIED (PUBLICKEY)";
        let hint = publickey_hint("/srv/src", origin, config, output).unwrap();
        assert!(
            hint.ends_with("git -C /srv/src remote set-url origin deploy@panel:owner/repo.git"),
            "{hint}"
        );
    }

    #[test]
    fn without_a_block_for_the_host_the_hint_adds_one() {
        let origin = "git@github.com:Meliorate-agency/vps-panel.git";
        let hint = publickey_hint("/root/vps-panel-src", origin, "", REFUSED).unwrap();
        assert!(
            hint.ends_with(
                "\n\nprintf '%s\\n' 'Host github_vps_panel' '  HostName github.com' '  User git' \
                 '  IdentityFile ~/.ssh/github_vps_panel' '  IdentitiesOnly yes' \
                 >> /root/.ssh/config\n\
                 git -C /root/vps-panel-src remote set-url origin \
                 git@github_vps_panel:Meliorate-agency/vps-panel.git"
            ),
            "{hint}"
        );
    }

    #[test]
    fn several_blocks_and_none_the_deploy_key_are_listed() {
        let config = "Host a\n  HostName github.com\nHost b\n  HostName GitHub.com\n\
                      Host c\n  HostName gitlab.com\n";
        let hint = publickey_hint("/d", "git@github.com:o/r.git", config, REFUSED).unwrap();
        let fix = "\n\ngit -C /d remote set-url origin git@<alias>:o/r.git";
        assert!(hint.contains("can read o/r, one of a, b in /root/.ssh/config"), "{hint}");
        assert!(hint.ends_with(fix), "{hint}");
    }

    #[test]
    fn an_alias_origin_means_its_key_is_not_on_the_repository() {
        let origin = "git@github_vps_panel:Meliorate-agency/vps-panel.git";
        let hint = publickey_hint("/root/vps-panel-src", origin, ROOT_CONFIG, REFUSED).unwrap();
        assert!(
            hint.contains(
                "github.com refused the key behind it (~/.ssh/github_vps_panel): that key is not \
                 authorized on Meliorate-agency/vps-panel"
            ),
            "{hint}"
        );
        assert!(hint.contains("public key (~/.ssh/github_vps_panel.pub)"), "{hint}");
        assert!(hint.ends_with("\n\nssh -T git@github_vps_panel"), "{hint}");
        assert!(!hint.contains("set-url"), "{hint}");

        let unknown = publickey_hint("/d", "git@gh_other:o/r.git", ROOT_CONFIG, REFUSED).unwrap();
        assert!(unknown.contains("the remote refused the key behind it: that key"), "{unknown}");
    }

    #[test]
    fn other_failures_get_no_hint() {
        let unresolved =
            "ssh: Could not resolve hostname github.com: Temporary failure in name resolution";
        for (origin, output) in [
            ("git@github.com:o/r.git", unresolved),
            ("https://github.com/o/r.git", REFUSED),
            ("/srv/mirror.git", REFUSED),
            ("", REFUSED),
        ] {
            assert_eq!(publickey_hint("/d", origin, ROOT_CONFIG, output), None, "{origin}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_update_check_fetches_with_the_agents_ssh_command() {
        use super::fetch_error;
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(d)
                .env_remove("GIT_SSH_COMMAND")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "git {args:?}: {stderr}");
        };
        git(&["init", "-q", "--bare", "o/r.git"]);
        git(&["clone", "-q", "o/r.git", "src"]);
        git(&["-C", "src", "commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["-C", "src", "push", "-q", "origin", "HEAD"]);
        let fake_ssh = d.join("fake-ssh");
        std::fs::write(
            &fake_ssh,
            "#!/bin/sh\n\
             [ \"$1\" = -G ] && exit 1\n\
             for last; do :; done\n\
             cd \"$(dirname \"$0\")\" && exec sh -c \"$last\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&["-C", "src", "remote", "set-url", "origin", "git@nowhere.invalid:o/r.git"]);
        git(&["-C", "src", "config", "core.sshCommand", &fake_ssh.display().to_string()]);
        git(&["-C", "src", "fetch", "-q"]);

        let src = d.join("src").display().to_string();
        assert!(
            fetch_error(&src).await.is_some(),
            "the check must fetch with the agent's GIT_SSH_COMMAND, which overrides \
             core.sshCommand, or it passes where the update fails"
        );
    }
}
