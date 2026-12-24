use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::TaskAccepted;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use tokio::process::Command;

type Step = &'static [&'static str];
type Recipe = &'static [Step];

#[derive(Clone, Copy)]
enum Check {
    SystemdUnit(&'static str),
    DockerContainer(&'static str),
    PgExtension(&'static str),
    Tailscale,
}

const MARIADB: Recipe = &[
    &["apt-get", "update"],
    &["apt-get", "install", "-y", "mariadb-server", "mariadb-client"],
    &["systemctl", "enable", "mariadb"],
    &["systemctl", "start", "mariadb"],
];

const POSTGRESQL: Recipe = &[
    &["apt-get", "update"],
    &["apt-get", "install", "-y", "postgresql", "postgresql-contrib"],
    &["systemctl", "enable", "postgresql"],
    &["systemctl", "start", "postgresql"],
];

const INSTALL_DOCKER: Step =
    &["sh", "-c", "command -v docker >/dev/null 2>&1 || apt-get install -y docker.io"];

pub(crate) const DOCKER_LOG_MAX_SIZE: &str = "max-size=10m";
pub(crate) const DOCKER_LOG_MAX_FILE: &str = "max-file=3";

const REDIS: Recipe = &[
    &["apt-get", "update"],
    &["apt-get", "install", "-y", "redis-server"],
    &["systemctl", "enable", "redis-server"],
    &["systemctl", "start", "redis-server"],
];

const QDRANT: Recipe = &[
    &["apt-get", "update"],
    INSTALL_DOCKER,
    &["systemctl", "enable", "docker"],
    &["systemctl", "start", "docker"],
    &["docker", "volume", "create", "qdrant_storage"],
    &[
        "docker",
        "run",
        "-d",
        "--name",
        "qdrant",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        "127.0.0.1:6333:6333",
        "-p",
        "127.0.0.1:6334:6334",
        "-v",
        "qdrant_storage:/qdrant/storage",
        "qdrant/qdrant",
    ],
];

const DOCKER: Recipe = &[
    &["apt-get", "update"],
    INSTALL_DOCKER,
    &["systemctl", "enable", "docker"],
    &["systemctl", "start", "docker"],
];

const NGINX: Recipe = &[
    &["apt-get", "update"],
    &["apt-get", "install", "-y", "nginx"],
    &["systemctl", "enable", "nginx"],
    &["systemctl", "start", "nginx"],
];

const PGADMIN: Recipe = &[
    &["apt-get", "update"],
    INSTALL_DOCKER,
    &["systemctl", "enable", "docker"],
    &["systemctl", "start", "docker"],
    &["docker", "volume", "create", "pgadmin_data"],
    &[
        "docker",
        "run",
        "-d",
        "--name",
        "pgadmin",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        "127.0.0.1:5050:80",
        "-e",
        PGADMIN_EMAIL_ARG,
        "-e",
        PGADMIN_PASSWORD_ARG,
        "--add-host=host.docker.internal:host-gateway",
        "-v",
        "pgadmin_data:/var/lib/pgadmin",
        "dpage/pgadmin4",
    ],
];

const PGADMIN_EMAIL_ARG: &str = "PGADMIN_DEFAULT_EMAIL=admin@example.com";
const PGADMIN_PASSWORD_ARG: &str = "PGADMIN_DEFAULT_PASSWORD=";

fn random_password() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

async fn pgadmin_data_has_a_login() -> bool {
    let Ok(out) = exec::run(
        "docker",
        ["volume", "inspect", "pgadmin_data", "--format", "{{.Mountpoint}}"],
    )
    .await
    else {
        return false;
    };
    let dir = out.stdout.trim();
    !dir.is_empty() && std::path::Path::new(dir).join("pgadmin4.db").is_file()
}

fn loggable_arg(arg: &str) -> &str {
    if arg.starts_with(PGADMIN_PASSWORD_ARG) {
        "PGADMIN_DEFAULT_PASSWORD=(not shown)"
    } else {
        arg
    }
}

const PHPMYADMIN: Recipe = &[
    &["apt-get", "update"],
    INSTALL_DOCKER,
    &["systemctl", "enable", "docker"],
    &["systemctl", "start", "docker"],
    &[
        "docker",
        "run",
        "-d",
        "--name",
        "phpmyadmin",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        "127.0.0.1:8081:80",
        "-e",
        "PMA_HOST=host.docker.internal",
        "--add-host=host.docker.internal:host-gateway",
        "phpmyadmin/phpmyadmin",
    ],
];

const ROUNDCUBE: Recipe = &[];

const PGVECTOR: Recipe = &[];

const TAILSCALE: Recipe = &[];

const N8N: Recipe = &[
    &["apt-get", "update"],
    INSTALL_DOCKER,
    &["systemctl", "enable", "docker"],
    &["systemctl", "start", "docker"],
    &["docker", "volume", "create", "n8n_data"],
    &[
        "docker",
        "run",
        "-d",
        "--name",
        "n8n",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        "127.0.0.1:5678:5678",
        "-v",
        "n8n_data:/home/node/.n8n",
        "n8nio/n8n",
    ],
];

#[derive(Serialize, Clone, Copy)]
pub struct RecipeInfo {
    pub slug: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub default_port: u16,
}

#[derive(Serialize)]
pub struct RecipeListItem {
    pub slug: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub default_port: u16,
    pub installed: bool,
    pub web_ui: bool,
    pub bind: Option<String>,
    pub update_available: Option<bool>,
}

const RECIPES: &[(RecipeInfo, Recipe, Check)] = &[
    (
        RecipeInfo {
            slug: "mariadb",
            name: "MariaDB",
            description: "Drop-in MySQL replacement (community fork). Listens on 3306.",
            default_port: 3306,
        },
        MARIADB,
        Check::SystemdUnit("mariadb"),
    ),
    (
        RecipeInfo {
            slug: "postgresql",
            name: "PostgreSQL",
            description: "Reliable relational database with rich SQL support. Listens on 5432.",
            default_port: 5432,
        },
        POSTGRESQL,
        Check::SystemdUnit("postgresql"),
    ),
    (
        RecipeInfo {
            slug: "pgvector",
            name: "pgvector",
            description: "PostgreSQL extension for vector similarity search / embeddings. Adds the `vector` type. Requires PostgreSQL — after installing, enable it per-database from the Postgres section.",
            default_port: 0,
        },
        PGVECTOR,
        Check::PgExtension("vector"),
    ),
    (
        RecipeInfo {
            slug: "redis",
            name: "Redis",
            description: "In-memory key-value store. Listens on 6379.",
            default_port: 6379,
        },
        REDIS,
        Check::SystemdUnit("redis-server"),
    ),
    (
        RecipeInfo {
            slug: "qdrant",
            name: "Qdrant",
            description: "Vector database (runs via Docker). REST 6333, gRPC 6334.",
            default_port: 6333,
        },
        QDRANT,
        Check::DockerContainer("qdrant"),
    ),
    (
        RecipeInfo {
            slug: "docker",
            name: "Docker",
            description: "Container runtime. Required for containerized apps and services.",
            default_port: 0,
        },
        DOCKER,
        Check::SystemdUnit("docker"),
    ),
    (
        RecipeInfo {
            slug: "nginx",
            name: "Nginx",
            description: "HTTP server and reverse proxy. Listens on 80/443.",
            default_port: 80,
        },
        NGINX,
        Check::SystemdUnit("nginx"),
    ),
    (
        RecipeInfo {
            slug: "pgadmin",
            name: "pgAdmin",
            description: "Web UI for PostgreSQL. Runs via Docker on port 5050. Login: admin@example.com and the password shown in its install task.",
            default_port: 5050,
        },
        PGADMIN,
        Check::DockerContainer("pgadmin"),
    ),
    (
        RecipeInfo {
            slug: "phpmyadmin",
            name: "phpMyAdmin",
            description: "Web UI for MariaDB / MySQL. Runs via Docker on port 8081.",
            default_port: 8081,
        },
        PHPMYADMIN,
        Check::DockerContainer("phpmyadmin"),
    ),
    (
        RecipeInfo {
            slug: "roundcube",
            name: "Roundcube",
            description: "Webmail for the panel's IMAP/SMTP server. Runs via Docker on port 8082. At login enter your mail server (e.g. mail.<domain>), email, and password.",
            default_port: 8082,
        },
        ROUNDCUBE,
        Check::DockerContainer("roundcube"),
    ),
    (
        RecipeInfo {
            slug: "n8n",
            name: "n8n",
            description: "Workflow automation with a visual editor and 400+ integrations. Runs via Docker on port 5678.",
            default_port: 5678,
        },
        N8N,
        Check::DockerContainer("n8n"),
    ),
    (
        RecipeInfo {
            slug: "tailscale",
            name: "Tailscale",
            description: "Private network between this server and your other devices (WireGuard). After installing, log in from this card.",
            default_port: 0,
        },
        TAILSCALE,
        Check::Tailscale,
    ),
];

struct DockerService {
    container_name: &'static str,
    host_port: u16,
    container_port: u16,
    image: &'static str,
    extra_args: &'static [&'static str],
}

const PGADMIN_SERVICE: DockerService = DockerService {
    container_name: "pgadmin",
    host_port: 5050,
    container_port: 80,
    image: "dpage/pgadmin4",
    extra_args: &[
        "--add-host=host.docker.internal:host-gateway",
        "-v",
        "pgadmin_data:/var/lib/pgadmin",
    ],
};

const PHPMYADMIN_SERVICE: DockerService = DockerService {
    container_name: "phpmyadmin",
    host_port: 8081,
    container_port: 80,
    image: "phpmyadmin/phpmyadmin",
    extra_args: &[
        "-e",
        "PMA_HOST=host.docker.internal",
        "--add-host=host.docker.internal:host-gateway",
    ],
};

const N8N_SERVICE: DockerService = DockerService {
    container_name: "n8n",
    host_port: 5678,
    container_port: 5678,
    image: "n8nio/n8n",
    extra_args: &["-v", "n8n_data:/home/node/.n8n"],
};

fn web_ui_service(slug: &str) -> Option<&'static DockerService> {
    match slug {
        "pgadmin" => Some(&PGADMIN_SERVICE),
        "phpmyadmin" => Some(&PHPMYADMIN_SERVICE),
        "n8n" => Some(&N8N_SERVICE),
        _ => None,
    }
}

fn lookup(slug: &str) -> Option<&'static (RecipeInfo, Recipe, Check)> {
    RECIPES.iter().find(|(info, _, _)| info.slug == slug)
}

async fn is_installed(check: Check) -> bool {
    match check {
        Check::SystemdUnit(unit) => matches!(
            Command::new("systemctl")
                .args(["status", unit])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await,
            Ok(s) if (0..=3).contains(&s.code().unwrap_or(-1))
        ),
        Check::DockerContainer(name) => matches!(
            Command::new("docker")
                .args(["container", "inspect", name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await,
            Ok(s) if s.success()
        ),
        Check::PgExtension(name) => pg_extension_available(name).await,
        Check::Tailscale => super::tailscale::installed().await,
    }
}

pub(crate) async fn pg_extension_available(name: &str) -> bool {
    let mut rd = match tokio::fs::read_dir("/usr/share/postgresql").await {
        Ok(rd) => rd,
        Err(_) => return false,
    };
    let control = format!("{name}.control");
    while let Ok(Some(entry)) = rd.next_entry().await {
        if entry.path().join("extension").join(&control).exists() {
            return true;
        }
    }
    false
}

const MARIADB_DOCKER_DROPIN_PATH: &str = "/etc/mysql/mariadb.conf.d/99-vps-panel-docker.cnf";

const MARIADB_DOCKER_DROPIN: &str = "# Managed by vps-panel — do not edit by hand.\n# Extends MariaDB bind so the Dockerised phpMyAdmin (PMA_HOST=host.docker.internal)\n# can reach MariaDB over the docker0 bridge. 172.17.0.1 is the bridge gateway and\n# is NOT reachable from outside the host. Keep UFW closed on 3306/tcp.\n\n[mysqld]\nbind-address = 127.0.0.1,172.17.0.1\n";

const MARIADB_UNIT_DROPIN_PATH: &str = "/etc/systemd/system/mariadb.service.d/10-vps-panel-docker.conf";

const MARIADB_UNIT_DROPIN: &str = "\
# Written by vps-panel-agent (quick_install.rs), and removed by it when
# /etc/mysql/mariadb.conf.d/99-vps-panel-docker.cnf no longer lists the docker
# bridge address (172.17.0.1) in bind-address. Do not edit by hand.
#
# That address exists only once Docker has created docker0, and mariadbd exits
# when it cannot bind an address.
[Unit]
# Ordering only, no Wants= or Requires=: MariaDB starts as before when Docker
# is stopped, disabled or removed.
After=docker.service
# The restarts below end: after 10 starts in 5 minutes the unit stays failed
# (MariaDB's own unit does not restart on an exit code so that a mistake in
# my.cnf cannot loop forever).
StartLimitIntervalSec=300
StartLimitBurst=10

[Service]
Restart=on-failure
RestartSec=5s
";

fn mariadb_bind_lists_bridge(cnf: &str) -> bool {
    cnf.lines().any(|line| {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        matches!(key.trim(), "bind-address" | "bind_address")
            && value.split(',').any(|addr| addr.trim() == "172.17.0.1")
    })
}

async fn sync_mariadb_docker_ordering() -> Option<&'static str> {
    let cnf = tokio::fs::read_to_string(MARIADB_DOCKER_DROPIN_PATH)
        .await
        .unwrap_or_default();
    let path = std::path::Path::new(MARIADB_UNIT_DROPIN_PATH);
    let current = tokio::fs::read_to_string(path).await.ok();
    let done = if mariadb_bind_lists_bridge(&cnf) {
        if current.as_deref() == Some(MARIADB_UNIT_DROPIN) {
            return None;
        }
        if let Err(e) = crate::fs_atomic::ensure_dir(path.parent().unwrap(), 0o755).await {
            tracing::warn!(error = %e, "could not create the mariadb.service.d directory");
            return None;
        }
        if let Err(e) = crate::fs_atomic::write(path, MARIADB_UNIT_DROPIN.as_bytes(), 0o644).await {
            tracing::warn!(error = %e, "could not write {MARIADB_UNIT_DROPIN_PATH}");
            return None;
        }
        "MariaDB now starts after Docker and is started again if it exits with an error"
    } else {
        current.as_ref()?;
        if let Err(e) = crate::fs_atomic::remove_if_exists(path).await {
            tracing::warn!(error = %e, "could not remove {MARIADB_UNIT_DROPIN_PATH}");
            return None;
        }
        let _ = tokio::fs::remove_dir(path.parent().unwrap()).await;
        "MariaDB no longer waits for Docker: it does not listen on the docker bridge address"
    };
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    Some(done)
}

async fn ensure_mariadb_docker_ordering() {
    if let Some(done) = sync_mariadb_docker_ordering().await {
        tracing::info!("{MARIADB_UNIT_DROPIN_PATH}: {done}");
    }
}

const POSTGRES_UNIT_DROPIN_PATH: &str =
    "/etc/systemd/system/postgresql@.service.d/10-vps-panel-docker.conf";

const POSTGRES_UNIT_DROPIN: &str = "\
# Written by vps-panel-agent. Do not edit by hand.
[Unit]
After=docker.service
";

fn postgres_lists_bridge(conf: &str) -> bool {
    active_listen_addresses(conf)
        .is_some_and(|v| v.split(',').any(|addr| addr.trim() == "172.17.0.1"))
}

async fn sync_postgres_docker_ordering() -> Option<&'static str> {
    let conf = match detect_postgres_version().await {
        Some(v) => tokio::fs::read_to_string(format!("/etc/postgresql/{v}/main/postgresql.conf"))
            .await
            .unwrap_or_default(),
        None => String::new(),
    };
    let path = std::path::Path::new(POSTGRES_UNIT_DROPIN_PATH);
    let current = tokio::fs::read_to_string(path).await.ok();
    let done = if postgres_lists_bridge(&conf) {
        if current.as_deref() == Some(POSTGRES_UNIT_DROPIN) {
            return None;
        }
        if let Err(e) = crate::fs_atomic::ensure_dir(path.parent().unwrap(), 0o755).await {
            tracing::warn!(error = %e, "could not create the postgresql@.service.d directory");
            return None;
        }
        if let Err(e) = crate::fs_atomic::write(path, POSTGRES_UNIT_DROPIN.as_bytes(), 0o644).await {
            tracing::warn!(error = %e, "could not write {POSTGRES_UNIT_DROPIN_PATH}");
            return None;
        }
        "PostgreSQL now starts after Docker"
    } else {
        current.as_ref()?;
        if let Err(e) = crate::fs_atomic::remove_if_exists(path).await {
            tracing::warn!(error = %e, "could not remove {POSTGRES_UNIT_DROPIN_PATH}");
            return None;
        }
        let _ = tokio::fs::remove_dir(path.parent().unwrap()).await;
        "PostgreSQL no longer waits for Docker: it does not listen on the docker bridge address"
    };
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    Some(done)
}

async fn ensure_postgres_docker_ordering() {
    if let Some(done) = sync_postgres_docker_ordering().await {
        tracing::info!("{POSTGRES_UNIT_DROPIN_PATH}: {done}");
    }
}

async fn sync_postgres_docker_ordering_logged(task: &crate::ipc::tasks::TaskHandle) {
    if let Some(done) = sync_postgres_docker_ordering().await {
        task.log(format!("{POSTGRES_UNIT_DROPIN_PATH}: {done}"));
    }
}

async fn restart_logged(task: &crate::ipc::tasks::TaskHandle, unit: &str) -> bool {
    task.log(format!("$ systemctl restart {unit}"));
    let res =
        exec::run_streaming("systemctl", ["restart", unit], |l| task.log(l.to_string())).await;
    if matches!(res, Ok(0)) {
        return true;
    }
    task.log(format!("systemctl restart {unit} failed: {res:?}"));
    false
}

async fn restart_mariadb_with(
    task: &crate::ipc::tasks::TaskHandle,
    previous: Option<&str>,
    want: &str,
    wanted_bind: &str,
) -> bool {
    let path = std::path::Path::new(MARIADB_DOCKER_DROPIN_PATH);
    if previous != Some(want) {
        if let Err(e) = crate::fs_atomic::write(path, want.as_bytes(), 0o644).await {
            task.log(format!("failed to write {MARIADB_DOCKER_DROPIN_PATH}: {e}"));
            return false;
        }
    }
    sync_mariadb_docker_ordering_logged(task).await;
    if restart_logged(task, "mariadb").await {
        let now = current_system_db_bind(3306).await;
        if now.as_deref() == Some(wanted_bind) {
            return true;
        }
        task.log(listener_mismatch("MariaDB", now.as_deref()));
    }
    if previous == Some(want) {
        return false;
    }
    task.log("putting the previous MariaDB address setting back".to_string());
    let put_back = match previous {
        Some(old) => crate::fs_atomic::write(path, old.as_bytes(), 0o644).await,
        None => crate::fs_atomic::remove_if_exists(path).await.map(|_| ()),
    };
    if let Err(e) = put_back {
        task.log(format!("could not put {MARIADB_DOCKER_DROPIN_PATH} back: {e}"));
    }
    sync_mariadb_docker_ordering_logged(task).await;
    if restart_logged(task, "mariadb").await {
        task.log("MariaDB runs again with its previous address setting".to_string());
    }
    false
}

fn listener_mismatch(engine: &str, now: Option<&str>) -> String {
    match now {
        Some("0.0.0.0") => format!("{engine} still listens on every address"),
        Some(_) => format!("{engine} still listens on this server only"),
        None => format!("{engine} does not listen on its port"),
    }
}

async fn sync_mariadb_docker_ordering_logged(task: &crate::ipc::tasks::TaskHandle) {
    if let Some(done) = sync_mariadb_docker_ordering().await {
        task.log(format!("{MARIADB_UNIT_DROPIN_PATH}: {done}"));
    }
}

async fn ensure_mariadb_docker_bridge_bind(task: &crate::ipc::tasks::TaskHandle) {
    let path = std::path::Path::new(MARIADB_DOCKER_DROPIN_PATH);
    let current = tokio::fs::read_to_string(path).await.ok();
    if current.as_deref() == Some(MARIADB_DOCKER_DROPIN) {
        task.log(format!(
            "{MARIADB_DOCKER_DROPIN_PATH} already up to date — MariaDB bridge bind unchanged"
        ));
        sync_mariadb_docker_ordering_logged(task).await;
    } else if current.as_deref() == Some(MARIADB_PUBLIC_DROPIN) {
        task.log(format!(
            "{MARIADB_DOCKER_DROPIN_PATH}: MariaDB listens on every interface, the docker bridge included"
        ));
        sync_mariadb_docker_ordering_logged(task).await;
    } else {
        task.log(format!(
            "writing {MARIADB_DOCKER_DROPIN_PATH} so MariaDB accepts connections from the docker bridge"
        ));
        if restart_mariadb_with(task, current.as_deref(), MARIADB_DOCKER_DROPIN, "127.0.0.1").await {
            task.log("mariadb restarted; bridge bind active".to_string());
        } else {
            task.log("phpMyAdmin will not be able to reach MariaDB".to_string());
        }
    }

    task.log("$ ufw allow in on docker0 to any port 3306 proto tcp".to_string());
    let ufw_res = exec::run_streaming(
        "ufw",
        [
            "allow", "in", "on", "docker0", "to", "any", "port", "3306", "proto", "tcp",
        ],
        |l| task.log(l.to_string()),
    )
    .await;
    match ufw_res {
        Ok(0) => task.log("UFW: docker0 → 3306 rule in place".to_string()),
        Ok(code) => task.log(format!(
            "ufw allow exited with code {code} — phpMyAdmin may still time out connecting to MariaDB"
        )),
        Err(e) => task.log(format!(
            "ufw allow error: {e} — phpMyAdmin may still time out connecting to MariaDB"
        )),
    }
}

async fn current_docker_env(name: &str, var: &str) -> Option<String> {
    let out = Command::new("docker")
        .args([
            "inspect",
            name,
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
        ])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let prefix = format!("{var}=");
    for line in stdout.lines() {
        if let Some(v) = line.strip_prefix(&prefix) {
            if v.is_empty() {
                return None;
            }
            return Some(v.to_string());
        }
    }
    None
}

async fn current_docker_bind(name: &str, host_port: u16) -> Option<String> {
    let format = format!(
        "{{{{range $p, $b := .HostConfig.PortBindings}}}}{{{{range $b}}}}\
         {{{{if eq .HostPort \"{host_port}\"}}}}ip={{{{.HostIp}}}};{{{{end}}}}\
         {{{{end}}}}{{{{end}}}}"
    );
    let out = Command::new("docker")
        .args(["inspect", "--format", &format, name])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_docker_bind(&String::from_utf8_lossy(&out.stdout))
}

fn parse_docker_bind(out: &str) -> Option<String> {
    let ip = out.split(';').find_map(|s| s.trim().strip_prefix("ip="))?;
    Some(if ip.is_empty() { "0.0.0.0".to_string() } else { ip.to_string() })
}

async fn current_docker_image_id(name: &str) -> Option<String> {
    let out = Command::new("docker")
        .args(["inspect", "--format", "{{.Image}}", name])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub(crate) async fn remote_image_config_digests(image: &str) -> Vec<String> {
    let out = match Command::new("docker")
        .args(["manifest", "inspect", "--verbose", image])
        .env("DOCKER_CLI_EXPERIMENTAL", "enabled")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let parsed: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let entries: Vec<&serde_json::Value> = match &parsed {
        serde_json::Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };

    let mut digests = Vec::new();
    for el in entries {
        let cfg = el
            .get("SchemaV2Manifest")
            .or_else(|| el.get("OCIManifest"))
            .and_then(|m| m.get("config"))
            .and_then(|c| c.get("digest"))
            .and_then(|d| d.as_str());
        if let Some(d) = cfg {
            digests.push(d.to_string());
        }
    }
    digests
}

async fn container_update_available(container: &str, image: &str) -> Option<bool> {
    let local = current_docker_image_id(container).await?;
    let remote = remote_image_config_digests(image).await;
    if remote.is_empty() {
        return None;
    }
    Some(!remote.contains(&local))
}

async fn current_system_db_bind(host_port: u16) -> Option<String> {
    let out = Command::new("ss")
        .args(["-tnlH"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let needle = format!(":{host_port}");
    let mut saw_public = false;
    let mut saw_listener = false;
    for line in stdout.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let local = fields[3];
        if !local.ends_with(&needle) {
            continue;
        }
        saw_listener = true;
        let ip = local.rsplit_once(':').map(|(ip, _)| ip).unwrap_or(local);
        let ip = ip.trim_start_matches('[').trim_end_matches(']');
        if ip == "0.0.0.0" || ip == "*" || ip == "::" {
            saw_public = true;
        }
    }
    if !saw_listener {
        return None;
    }
    Some(if saw_public {
        "0.0.0.0".to_string()
    } else {
        "127.0.0.1".to_string()
    })
}

#[derive(Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub check_updates: bool,
}

pub async fn list(Query(params): Query<ListParams>) -> Json<Vec<RecipeListItem>> {
    let checks = RECIPES.iter().map(|(_, _, c)| is_installed(*c));
    let installed_flags = join_all(checks).await;

    let mut items: Vec<RecipeListItem> = Vec::with_capacity(RECIPES.len());
    for ((info, _, _), installed) in RECIPES.iter().zip(installed_flags) {
        let svc = web_ui_service(info.slug);
        let web_ui = svc.is_some();
        let bind = if installed {
            if let Some(s) = svc {
                current_docker_bind(s.container_name, s.host_port).await
            } else if info.slug == "mariadb" {
                current_system_db_bind(3306).await
            } else if info.slug == "postgresql" {
                current_system_db_bind(5432).await
            } else {
                None
            }
        } else {
            None
        };
        items.push(RecipeListItem {
            slug: info.slug,
            name: info.name,
            description: info.description,
            default_port: info.default_port,
            installed,
            web_ui,
            bind,
            update_available: None,
        });
    }

    if params.check_updates {
        if let Some(item) = items.iter_mut().find(|i| i.slug == "n8n" && i.installed) {
            item.update_available = tokio::time::timeout(
                std::time::Duration::from_secs(6),
                container_update_available("n8n", "n8nio/n8n"),
            )
            .await
            .ok()
            .flatten();
        }
    }

    Json(items)
}

pub async fn run(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> AgentResult<Json<TaskAccepted>> {
    let (info, recipe, check) = lookup(&slug)
        .ok_or_else(|| AgentError::Invalid(format!("unknown package: {slug}")))?;

    let kind = format!("quick-install:{}", info.slug);
    if state.tasks.any_live_kind(&kind) {
        return Err(AgentError::Conflict(format!(
            "{} is already being installed - wait for it to finish",
            info.name
        )));
    }
    let task = state.tasks.create(&kind);
    let task_id = task.id.clone();
    let display_name = info.name;
    let check = *check;
    let slug_owned = slug.clone();
    let panel_db = state.panel_db.clone();

    tokio::spawn(async move {
        task.start();
        task.log(format!("starting install: {display_name}"));

        if slug_owned == "roundcube" {
            install_roundcube_dynamic(task).await;
            return;
        }

        if slug_owned == "pgvector" {
            install_pgvector_dynamic(task).await;
            return;
        }

        if slug_owned == "tailscale" {
            super::tailscale::install(task).await;
            return;
        }

        let pgadmin_password = (slug_owned == "pgadmin").then(random_password);
        let pgadmin_keeps_its_login = pgadmin_password.is_some() && pgadmin_data_has_a_login().await;

        for (idx, step) in recipe.iter().enumerate() {
            let cmd = step[0];
            let args: Vec<String> = step[1..]
                .iter()
                .map(|arg| match &pgadmin_password {
                    Some(password) if *arg == PGADMIN_PASSWORD_ARG => format!("{PGADMIN_PASSWORD_ARG}{password}"),
                    _ => arg.to_string(),
                })
                .collect();
            let shown: Vec<&str> = args.iter().map(|a| loggable_arg(a)).collect();
            task.log(format!("[{}/{}] $ {} {}", idx + 1, recipe.len(), cmd, shown.join(" ")));

            let res = exec::run_streaming_envs(
                cmd,
                args.iter(),
                [("DEBIAN_FRONTEND", "noninteractive")],
                |line: &str| task.log(line.to_string()),
            )
            .await;

            match res {
                Ok(0) => {}
                Ok(code) => {
                    task.log(format!("step exited with code {code}"));
                    remove_unstarted_container(check, &task).await;
                    task.finish(false);
                    return;
                }
                Err(e) => {
                    task.log(format!("step error: {e}"));
                    remove_unstarted_container(check, &task).await;
                    task.finish(false);
                    return;
                }
            }
        }

        if slug_owned == "phpmyadmin" {
            ensure_mariadb_docker_bridge_bind(&task).await;

            let slots: Vec<String> = panel_db
                .with(|conn| {
                    let mut stmt = conn.prepare(
                        "SELECT domain FROM sites
                          WHERE mode = 'port' AND upstream_port = 8081
                          ORDER BY domain",
                    )?;
                    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                    Ok::<Vec<String>, rusqlite::Error>(
                        rows.filter_map(Result::ok).collect(),
                    )
                })
                .unwrap_or_default();
            match slots.len() {
                1 => {
                    let uri = format!("https://{}/", slots[0]);
                    task.log(format!(
                        "auto-detected /domains slot {} → setting PMA_ABSOLUTE_URI={uri}",
                        slots[0]
                    ));
                    let ok = recreate_phpmyadmin("127.0.0.1", &uri, &task).await;
                    if !ok {
                        task.log(
                            "WARNING: PMA_ABSOLUTE_URI auto-set failed — set it manually via the phpMyAdmin Settings cog"
                                .to_string(),
                        );
                    }
                }
                0 => {
                    task.log(
                        "no /domains slot points at port 8081 yet — when you add one, click the phpMyAdmin Settings cog to set PMA_ABSOLUTE_URI. Without it, the HTTPS login page shows a 'failed to set session cookie' error."
                            .to_string(),
                    );
                }
                _ => {
                    task.log(format!(
                        "multiple /domains slots point at port 8081 ({}) — pick one via the phpMyAdmin Settings cog",
                        slots.join(", ")
                    ));
                }
            }
        }

        if slug_owned == "pgadmin" {
            ensure_postgres_docker_bridge_bind(&task).await;
        }

        if let Some(password) = &pgadmin_password {
            if pgadmin_keeps_its_login {
                task.log(
                    "pgAdmin login: the pgadmin_data volume of an earlier install is still there, so pgAdmin \
                     keeps the login it had then (admin@example.com / changeme unless it was changed). \
                     The password generated for this install is not used."
                        .to_string(),
                );
            } else {
                task.log(format!("pgAdmin login: admin@example.com, password: {password}"));
                task.log(
                    "Change the password in pgAdmin (user menu, top right, Change Password). The one above \
                     stays readable on the server: docker inspect pgadmin | grep PGADMIN_DEFAULT_PASSWORD"
                        .to_string(),
                );
            }
        }

        task.log(format!("{display_name} installed successfully"));
        task.finish(true);
    });

    Ok(Json(TaskAccepted { task_id }))
}

async fn remove_unstarted_container(check: Check, task: &crate::ipc::tasks::TaskHandle) {
    let Check::DockerContainer(name) = check else {
        return;
    };
    let status = exec::run(
        "docker",
        ["container", "inspect", "--format", "{{.State.Status}}", name],
    )
    .await
    .map(|o| o.stdout.trim().to_string())
    .unwrap_or_default();
    if status == "created" {
        task.log(format!(
            "removing the {name} container that never started, so the install can be run again"
        ));
        let _ = exec::run("docker", ["rm", name]).await;
    }
}

async fn detect_mail_hostname() -> Option<String> {
    let out = Command::new("postconf")
        .args(["-h", "myhostname"])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        return None;
    }
    if s.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    if !s.contains('.') {
        return None;
    }
    Some(s)
}

async fn install_roundcube_dynamic(task: crate::ipc::tasks::TaskHandle) {
    let prep: &[&[&str]] = &[
        &["apt-get", "update"],
        INSTALL_DOCKER,
        &["systemctl", "enable", "docker"],
        &["systemctl", "start", "docker"],
        &["docker", "volume", "create", "roundcube_db"],
        &["docker", "volume", "create", "roundcube_config"],
    ];
    let total = prep.len() + 1;
    for (idx, step) in prep.iter().enumerate() {
        let cmd = step[0];
        let args = &step[1..];
        task.log(format!(
            "[{}/{}] $ {} {}",
            idx + 1,
            total,
            cmd,
            args.join(" ")
        ));
        let res = exec::run_streaming_envs(
            cmd,
            args.iter().copied(),
            [("DEBIAN_FRONTEND", "noninteractive")],
            |line: &str| task.log(line.to_string()),
        )
        .await;
        match res {
            Ok(0) => {}
            Ok(code) => {
                task.log(format!("step exited with code {code}"));
                task.finish(false);
                return;
            }
            Err(e) => {
                task.log(format!("step error: {e}"));
                task.finish(false);
                return;
            }
        }
    }

    let mail_host = match detect_mail_hostname().await {
        Some(h) => {
            task.log(format!("detected mail hostname from postfix: {h}"));
            h
        }
        None => {
            task.log(
                "could not detect mail hostname from postfix; defaulting to localhost. \
                 You will need to edit ROUNDCUBEMAIL_DEFAULT_HOST manually."
                    .to_string(),
            );
            "localhost".to_string()
        }
    };

    write_roundcube_sieve_conf().await;

    let default_host = format!("ROUNDCUBEMAIL_DEFAULT_HOST=ssl://{mail_host}");
    let smtp_server = format!("ROUNDCUBEMAIL_SMTP_SERVER=tls://{mail_host}");
    let mail_host_arg = format!("--add-host={mail_host}:host-gateway");
    let mail_alias_arg = if mail_host.starts_with("mail.") {
        None
    } else {
        Some(format!("--add-host=mail.{mail_host}:host-gateway"))
    };
    let mut docker_args: Vec<&str> = vec![
        "run",
        "-d",
        "--name",
        "roundcube",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        "127.0.0.1:8082:80",
        "-e",
        "ROUNDCUBEMAIL_DB_TYPE=sqlite",
        "-e",
        &default_host,
        "-e",
        "ROUNDCUBEMAIL_DEFAULT_PORT=993",
        "-e",
        &smtp_server,
        "-e",
        "ROUNDCUBEMAIL_SMTP_PORT=587",
        "--add-host=host.docker.internal:host-gateway",
        &mail_host_arg,
    ];
    if let Some(arg) = &mail_alias_arg {
        docker_args.push(arg);
    }
    docker_args.extend([
        "-v",
        "roundcube_db:/var/roundcube/db",
        "-v",
        "roundcube_config:/var/roundcube/config",
        "roundcube/roundcubemail:1.6.x-apache",
    ]);
    task.log(format!("[{total}/{total}] $ docker {}", docker_args.join(" ")));
    let res = exec::run_streaming("docker", docker_args.iter().copied(), |l| {
        task.log(l.to_string())
    })
    .await;
    match res {
        Ok(0) => {
            task.log("Roundcube installed successfully".to_string());
            task.finish(true);
        }
        Ok(code) => {
            task.log(format!("docker run exited with code {code}"));
            remove_unstarted_container(Check::DockerContainer("roundcube"), &task).await;
            task.finish(false);
        }
        Err(e) => {
            task.log(format!("docker run error: {e}"));
            remove_unstarted_container(Check::DockerContainer("roundcube"), &task).await;
            task.finish(false);
        }
    }
}

async fn install_pgvector_dynamic(task: crate::ipc::tasks::TaskHandle) {
    let version = match detect_postgres_version().await {
        Some(v) => {
            task.log(format!("detected PostgreSQL major version {v}"));
            v
        }
        None => {
            task.log(
                "PostgreSQL is not installed — install it first, then install pgvector."
                    .to_string(),
            );
            task.finish(false);
            return;
        }
    };

    let package = format!("postgresql-{version}-pgvector");
    let steps: [Vec<&str>; 2] = [
        vec!["apt-get", "update"],
        vec!["apt-get", "install", "-y", package.as_str()],
    ];
    let total = steps.len();
    for (idx, step) in steps.iter().enumerate() {
        let cmd = step[0];
        let args = &step[1..];
        task.log(format!(
            "[{}/{}] $ {} {}",
            idx + 1,
            total,
            cmd,
            args.join(" ")
        ));
        let res = exec::run_streaming_envs(
            cmd,
            args.iter().copied(),
            [("DEBIAN_FRONTEND", "noninteractive")],
            |line: &str| task.log(line.to_string()),
        )
        .await;
        match res {
            Ok(0) => {}
            Ok(code) => {
                task.log(format!("step exited with code {code}"));
                task.finish(false);
                return;
            }
            Err(e) => {
                task.log(format!("step error: {e}"));
                task.finish(false);
                return;
            }
        }
    }

    task.log(
        "pgvector installed. Now enable it per-database from the Postgres section (CREATE EXTENSION vector)."
            .to_string(),
    );
    task.finish(true);
}

const ROUNDCUBE_SIEVE_CONF_NAME: &str = "vps-panel-managesieve.php";
const ROUNDCUBE_SIEVE_CONF: &str = "<?php\n\
// Managed by vps-panel (agent/src/handlers/quick_install.rs).\n\
$config['plugins'] = array_values(array_unique(array_merge($config['plugins'] ?? [], ['managesieve'])));\n\
$config['managesieve_host'] = 'tls://%h:4190';\n\
$config['managesieve_vacation'] = 1;\n";

async fn write_roundcube_sieve_conf() -> bool {
    let speaks_sieve = exec::run("doveconf", ["-h", "protocols"])
        .await
        .is_ok_and(|o| o.stdout.split_whitespace().any(|p| p == "sieve"));
    if !speaks_sieve {
        return false;
    }
    let Ok(out) = exec::run(
        "docker",
        ["volume", "inspect", "roundcube_config", "--format", "{{.Mountpoint}}"],
    )
    .await
    else {
        return false;
    };
    let dir = out.stdout.trim();
    if dir.is_empty() {
        return false;
    }
    let path = std::path::Path::new(dir).join(ROUNDCUBE_SIEVE_CONF_NAME);
    if tokio::fs::read_to_string(&path).await.ok().as_deref() == Some(ROUNDCUBE_SIEVE_CONF) {
        return false;
    }
    match crate::fs_atomic::write(&path, ROUNDCUBE_SIEVE_CONF.as_bytes(), 0o644).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "could not write {}", path.display());
            false
        }
    }
}

pub async fn ensure_roundcube_managesieve() {
    ensure_mariadb_docker_ordering().await;
    ensure_postgres_docker_ordering().await;
    if write_roundcube_sieve_conf().await {
        let _ = exec::run("docker", ["restart", "roundcube"]).await;
        tracing::info!("roundcube: filters and out of office on");
    }
}

pub(crate) async fn roundcube_mail_host() -> Option<String> {
    let host = current_docker_env("roundcube", "ROUNDCUBEMAIL_DEFAULT_HOST").await?;
    let host = host.rsplit("://").next().unwrap_or_default().trim();
    (!host.is_empty()).then(|| host.to_string())
}

#[derive(Serialize)]
pub struct RoundcubeSettings {
    pub mail_host: String,
    pub imap_port: u16,
    pub smtp_port: u16,
    pub detected_mail_host: Option<String>,
    pub in_sync: bool,
}

pub async fn get_roundcube_settings() -> AgentResult<Json<RoundcubeSettings>> {
    let env_out = exec::run(
        "docker",
        [
            "inspect",
            "roundcube",
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
        ],
    )
    .await
    .map_err(|e| AgentError::Other(anyhow::anyhow!("docker inspect failed: {e}")))?;
    let mut mail_host = String::new();
    let mut imap_port = 993u16;
    let mut smtp_port = 587u16;
    for line in env_out.stdout.lines() {
        if let Some(v) = line.strip_prefix("ROUNDCUBEMAIL_DEFAULT_HOST=") {
            mail_host = v
                .trim_start_matches("ssl://")
                .trim_start_matches("tls://")
                .trim_start_matches("tcp://")
                .to_string();
        } else if let Some(v) = line.strip_prefix("ROUNDCUBEMAIL_DEFAULT_PORT=") {
            imap_port = v.parse().unwrap_or(993);
        } else if let Some(v) = line.strip_prefix("ROUNDCUBEMAIL_SMTP_PORT=") {
            smtp_port = v.parse().unwrap_or(587);
        }
    }
    let detected_mail_host = detect_mail_hostname().await;
    let in_sync = match detected_mail_host.as_deref() {
        Some(d) => d == mail_host,
        None => false,
    };
    Ok(Json(RoundcubeSettings {
        mail_host,
        imap_port,
        smtp_port,
        detected_mail_host,
        in_sync,
    }))
}

#[derive(Deserialize)]
pub struct UpdateRoundcubeSettingsReq {
    pub mail_host: String,
    pub imap_port: u16,
    pub smtp_port: u16,
}

pub async fn update_roundcube_settings(
    State(state): State<AppState>,
    Json(req): Json<UpdateRoundcubeSettingsReq>,
) -> AgentResult<Json<TaskAccepted>> {
    let mail_host = req.mail_host.trim().to_string();
    if mail_host.is_empty() {
        return Err(AgentError::Invalid("mail_host required".into()));
    }
    if !mail_host.contains('.') {
        return Err(AgentError::Invalid(
            "mail_host must be an FQDN (TLS cert verification requires a dotted name)".into(),
        ));
    }
    if mail_host.parse::<std::net::IpAddr>().is_ok() {
        return Err(AgentError::Invalid(
            "mail_host must be a hostname, not an IP (TLS SNI uses the name)".into(),
        ));
    }
    let safe = mail_host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !safe {
        return Err(AgentError::Invalid(
            "mail_host may only contain letters, digits, hyphens and dots".into(),
        ));
    }
    if !(1..=65535).contains(&req.imap_port) {
        return Err(AgentError::Invalid("imap_port out of range".into()));
    }
    if !(1..=65535).contains(&req.smtp_port) {
        return Err(AgentError::Invalid("smtp_port out of range".into()));
    }

    let task = state.tasks.create("quick-install-settings:roundcube");
    let task_id = task.id.clone();
    let imap_port = req.imap_port;
    let smtp_port = req.smtp_port;

    tokio::spawn(async move {
        task.start();

        task.log(format!(
            "applying settings: mail_host={mail_host} imap={imap_port} smtp={smtp_port}"
        ));

        task.log("$ docker stop roundcube".to_string());
        let _ = exec::run_streaming("docker", ["stop", "roundcube"], |l| {
            task.log(l.to_string())
        })
        .await;

        task.log("$ docker rm roundcube".to_string());
        let _ = exec::run_streaming("docker", ["rm", "roundcube"], |l| {
            task.log(l.to_string())
        })
        .await;

        task.log(
            "$ docker volume rm roundcube_config (forces config.inc.php regeneration)"
                .to_string(),
        );
        let _ = exec::run_streaming("docker", ["volume", "rm", "roundcube_config"], |l| {
            task.log(l.to_string())
        })
        .await;
        task.log("$ docker volume create roundcube_config".to_string());
        let _ = exec::run_streaming(
            "docker",
            ["volume", "create", "roundcube_config"],
            |l| task.log(l.to_string()),
        )
        .await;
        write_roundcube_sieve_conf().await;

        let default_host = format!("ROUNDCUBEMAIL_DEFAULT_HOST=ssl://{mail_host}");
        let imap_port_env = format!("ROUNDCUBEMAIL_DEFAULT_PORT={imap_port}");
        let smtp_server = format!("ROUNDCUBEMAIL_SMTP_SERVER=tls://{mail_host}");
        let smtp_port_env = format!("ROUNDCUBEMAIL_SMTP_PORT={smtp_port}");
        let mail_host_arg = format!("--add-host={mail_host}:host-gateway");
        let mail_alias_arg = if mail_host.starts_with("mail.") {
            None
        } else {
            Some(format!("--add-host=mail.{mail_host}:host-gateway"))
        };
        let mut docker_args: Vec<&str> = vec![
            "run",
            "-d",
            "--name",
            "roundcube",
            "--restart",
            "unless-stopped",
            "--log-opt",
            DOCKER_LOG_MAX_SIZE,
            "--log-opt",
            DOCKER_LOG_MAX_FILE,
            "-p",
            "127.0.0.1:8082:80",
            "-e",
            "ROUNDCUBEMAIL_DB_TYPE=sqlite",
            "-e",
            &default_host,
            "-e",
            &imap_port_env,
            "-e",
            &smtp_server,
            "-e",
            &smtp_port_env,
            "--add-host=host.docker.internal:host-gateway",
            &mail_host_arg,
        ];
        if let Some(arg) = &mail_alias_arg {
            docker_args.push(arg);
        }
        docker_args.extend([
            "-v",
            "roundcube_db:/var/roundcube/db",
            "-v",
            "roundcube_config:/var/roundcube/config",
            "roundcube/roundcubemail:1.6.x-apache",
        ]);
        task.log(format!("$ docker {}", docker_args.join(" ")));
        let res = exec::run_streaming("docker", docker_args.iter().copied(), |l| {
            task.log(l.to_string())
        })
        .await;
        match res {
            Ok(0) => {
                task.log("Roundcube settings applied".to_string());
                task.finish(true);
            }
            Ok(code) => {
                task.log(format!("docker run exited with code {code}"));
                task.finish(false);
            }
            Err(e) => {
                task.log(format!("docker run error: {e}"));
                task.finish(false);
            }
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

#[derive(Serialize)]
pub struct N8nSettings {
    pub host: String,
    pub protocol: String,
    pub webhook_url: String,
    pub bind: String,
    pub suggested_domains: Vec<String>,
}

pub async fn get_n8n_settings(
    State(state): State<AppState>,
) -> AgentResult<Json<N8nSettings>> {
    let env_out = exec::run(
        "docker",
        [
            "inspect",
            "n8n",
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
        ],
    )
    .await
    .map_err(|e| AgentError::Other(anyhow::anyhow!("docker inspect failed: {e}")))?;

    let mut host = String::new();
    let mut protocol = String::new();
    let mut webhook_url = String::new();
    for line in env_out.stdout.lines() {
        if let Some(v) = line.strip_prefix("N8N_HOST=") {
            host = v.to_string();
        } else if let Some(v) = line.strip_prefix("N8N_PROTOCOL=") {
            protocol = v.to_string();
        } else if let Some(v) = line.strip_prefix("WEBHOOK_URL=") {
            webhook_url = v.to_string();
        }
    }

    let bind = current_docker_bind("n8n", 5678)
        .await
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let suggested_domains: Vec<String> = state
        .panel_db
        .with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT domain FROM sites
                  WHERE mode = 'port' AND upstream_port = 5678
                  ORDER BY domain",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok::<Vec<String>, rusqlite::Error>(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();

    Ok(Json(N8nSettings {
        host,
        protocol,
        webhook_url,
        bind,
        suggested_domains,
    }))
}

#[derive(Deserialize)]
pub struct UpdateN8nSettingsReq {
    pub host: String,
    pub protocol: String,
    pub webhook_url: String,
}

pub async fn update_n8n_settings(
    State(state): State<AppState>,
    Json(req): Json<UpdateN8nSettingsReq>,
) -> AgentResult<Json<TaskAccepted>> {
    let host = req.host.trim().to_string();
    let protocol = req.protocol.trim().to_lowercase();
    let webhook_url = req.webhook_url.trim().to_string();

    if host.is_empty() {
        return Err(AgentError::Invalid("host required".into()));
    }
    if !host.contains('.') {
        return Err(AgentError::Invalid(
            "host must be an FQDN (e.g. n8n.example.com)".into(),
        ));
    }
    let safe_host = host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !safe_host {
        return Err(AgentError::Invalid(
            "host may only contain letters, digits, hyphens and dots".into(),
        ));
    }
    if protocol != "http" && protocol != "https" {
        return Err(AgentError::Invalid(
            "protocol must be http or https".into(),
        ));
    }
    if webhook_url.is_empty() {
        return Err(AgentError::Invalid("webhook_url required".into()));
    }
    if !webhook_url.starts_with("http://") && !webhook_url.starts_with("https://") {
        return Err(AgentError::Invalid(
            "webhook_url must start with http:// or https://".into(),
        ));
    }
    let safe_url = webhook_url
        .chars()
        .all(|c| !matches!(c, '\n' | '\r' | ' ' | '"' | '\'' | '`' | '$' | ';'));
    if !safe_url {
        return Err(AgentError::Invalid(
            "webhook_url contains disallowed characters".into(),
        ));
    }

    let bind = current_docker_bind("n8n", 5678)
        .await
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let task = state.tasks.create("quick-install-settings:n8n");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        task.log(format!(
            "applying settings: host={host} protocol={protocol} webhook_url={webhook_url} bind={bind}"
        ));

        task.log("$ docker stop n8n".to_string());
        let _ = exec::run_streaming("docker", ["stop", "n8n"], |l| task.log(l.to_string())).await;
        task.log("$ docker rm n8n".to_string());
        let _ = exec::run_streaming("docker", ["rm", "n8n"], |l| task.log(l.to_string())).await;

        let port_arg = format!("{bind}:5678:5678");
        let host_env = format!("N8N_HOST={host}");
        let protocol_env = format!("N8N_PROTOCOL={protocol}");
        let webhook_env = format!("WEBHOOK_URL={webhook_url}");
        let editor_env = format!("N8N_EDITOR_BASE_URL={webhook_url}");
        let docker_args: Vec<&str> = vec![
            "run",
            "-d",
            "--name",
            "n8n",
            "--restart",
            "unless-stopped",
            "--log-opt",
            DOCKER_LOG_MAX_SIZE,
            "--log-opt",
            DOCKER_LOG_MAX_FILE,
            "-p",
            &port_arg,
            "-e",
            &host_env,
            "-e",
            &protocol_env,
            "-e",
            &webhook_env,
            "-e",
            &editor_env,
            "-v",
            "n8n_data:/home/node/.n8n",
            "n8nio/n8n",
        ];
        task.log(format!("$ docker {}", docker_args.join(" ")));
        let res = exec::run_streaming("docker", docker_args.iter().copied(), |l| {
            task.log(l.to_string())
        })
        .await;
        match res {
            Ok(0) => {
                task.log("n8n settings applied".to_string());
                task.finish(true);
            }
            Ok(code) => {
                task.log(format!("docker run exited with code {code}"));
                task.finish(false);
            }
            Err(e) => {
                task.log(format!("docker run error: {e}"));
                task.finish(false);
            }
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

pub async fn update_n8n(State(state): State<AppState>) -> AgentResult<Json<TaskAccepted>> {
    let host = current_docker_env("n8n", "N8N_HOST").await;
    let protocol = current_docker_env("n8n", "N8N_PROTOCOL").await;
    let webhook_url = current_docker_env("n8n", "WEBHOOK_URL").await;
    let editor_url = current_docker_env("n8n", "N8N_EDITOR_BASE_URL").await;
    let bind = current_docker_bind("n8n", 5678)
        .await
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let task = state.tasks.create("quick-install-update:n8n");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        task.log("updating n8n to the latest n8nio/n8n image".to_string());

        task.log("$ docker pull n8nio/n8n".to_string());
        let pull = exec::run_streaming("docker", ["pull", "n8nio/n8n"], |l| {
            task.log(l.to_string())
        })
        .await;
        if !matches!(pull, Ok(0)) {
            task.log(format!(
                "docker pull failed ({pull:?}) — container left running on the current image"
            ));
            task.finish(false);
            return;
        }

        task.log("$ docker stop n8n".to_string());
        let _ = exec::run_streaming("docker", ["stop", "n8n"], |l| task.log(l.to_string())).await;
        task.log("$ docker rm n8n".to_string());
        let _ = exec::run_streaming("docker", ["rm", "n8n"], |l| task.log(l.to_string())).await;

        let port_arg = format!("{bind}:5678:5678");
        let mut docker_args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            "n8n".into(),
            "--restart".into(),
            "unless-stopped".into(),
            "--log-opt".into(),
            DOCKER_LOG_MAX_SIZE.into(),
            "--log-opt".into(),
            DOCKER_LOG_MAX_FILE.into(),
            "-p".into(),
            port_arg,
        ];
        for (key, val) in [
            ("N8N_HOST", &host),
            ("N8N_PROTOCOL", &protocol),
            ("WEBHOOK_URL", &webhook_url),
            ("N8N_EDITOR_BASE_URL", &editor_url),
        ] {
            if let Some(v) = val {
                if !v.is_empty() {
                    docker_args.push("-e".into());
                    docker_args.push(format!("{key}={v}"));
                }
            }
        }
        docker_args.push("-v".into());
        docker_args.push("n8n_data:/home/node/.n8n".into());
        docker_args.push("n8nio/n8n".into());

        task.log(format!("$ docker {}", docker_args.join(" ")));
        let res = exec::run_streaming("docker", docker_args.iter().map(String::as_str), |l| {
            task.log(l.to_string())
        })
        .await;
        match res {
            Ok(0) => {
                task.log("n8n updated and restarted".to_string());
                task.finish(true);
            }
            Ok(code) => {
                task.log(format!("docker run exited with code {code}"));
                task.finish(false);
            }
            Err(e) => {
                task.log(format!("docker run error: {e}"));
                task.finish(false);
            }
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

#[derive(Serialize)]
pub struct PhpMyAdminSettings {
    pub absolute_uri: String,
    pub bind: String,
    pub suggested_domains: Vec<String>,
}

pub async fn get_phpmyadmin_settings(
    State(state): State<AppState>,
) -> AgentResult<Json<PhpMyAdminSettings>> {
    let absolute_uri = current_docker_env("phpmyadmin", "PMA_ABSOLUTE_URI")
        .await
        .unwrap_or_default();
    let bind = current_docker_bind("phpmyadmin", 8081)
        .await
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let suggested_domains: Vec<String> = state
        .panel_db
        .with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT domain FROM sites
                  WHERE mode = 'port' AND upstream_port = 8081
                  ORDER BY domain",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok::<Vec<String>, rusqlite::Error>(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();

    Ok(Json(PhpMyAdminSettings {
        absolute_uri,
        bind,
        suggested_domains,
    }))
}

#[derive(Deserialize)]
pub struct UpdatePhpMyAdminSettingsReq {
    pub absolute_uri: String,
}

pub async fn update_phpmyadmin_settings(
    State(state): State<AppState>,
    Json(req): Json<UpdatePhpMyAdminSettingsReq>,
) -> AgentResult<Json<TaskAccepted>> {
    let absolute_uri = req.absolute_uri.trim().to_string();

    if !absolute_uri.is_empty() {
        if !absolute_uri.starts_with("http://") && !absolute_uri.starts_with("https://") {
            return Err(AgentError::Invalid(
                "absolute_uri must start with http:// or https://".into(),
            ));
        }
        let safe = absolute_uri
            .chars()
            .all(|c| !matches!(c, '\n' | '\r' | ' ' | '"' | '\'' | '`' | '$' | ';'));
        if !safe {
            return Err(AgentError::Invalid(
                "absolute_uri contains disallowed characters".into(),
            ));
        }
        let after_scheme = absolute_uri
            .splitn(2, "://")
            .nth(1)
            .unwrap_or("");
        let host_part = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        if host_part.is_empty() || !host_part.contains('.') {
            return Err(AgentError::Invalid(
                "absolute_uri must contain a host with a dot (e.g. https://pma.example.com/)".into(),
            ));
        }
    }

    let bind = current_docker_bind("phpmyadmin", 8081)
        .await
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let task = state.tasks.create("quick-install-settings:phpmyadmin");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        if absolute_uri.is_empty() {
            task.log(format!("clearing PMA_ABSOLUTE_URI (bind={bind})"));
        } else {
            task.log(format!(
                "applying settings: PMA_ABSOLUTE_URI={absolute_uri} bind={bind}"
            ));
        }

        let ok = recreate_phpmyadmin(&bind, &absolute_uri, &task).await;
        if ok {
            ensure_mariadb_docker_bridge_bind(&task).await;
            task.log("phpMyAdmin settings applied".to_string());
            task.finish(true);
        } else {
            task.finish(false);
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

async fn recreate_phpmyadmin(
    bind: &str,
    uri: &str,
    task: &crate::ipc::tasks::TaskHandle,
) -> bool {
    task.log("$ docker stop phpmyadmin".to_string());
    let _ = exec::run_streaming("docker", ["stop", "phpmyadmin"], |l| {
        task.log(l.to_string())
    })
    .await;
    task.log("$ docker rm phpmyadmin".to_string());
    let _ = exec::run_streaming("docker", ["rm", "phpmyadmin"], |l| {
        task.log(l.to_string())
    })
    .await;

    let port_arg = format!("{bind}:8081:80");
    let pma_env = format!("PMA_ABSOLUTE_URI={uri}");
    let mut docker_args: Vec<&str> = vec![
        "run",
        "-d",
        "--name",
        "phpmyadmin",
        "--restart",
        "unless-stopped",
        "--log-opt",
        DOCKER_LOG_MAX_SIZE,
        "--log-opt",
        DOCKER_LOG_MAX_FILE,
        "-p",
        port_arg.as_str(),
        "-e",
        "PMA_HOST=host.docker.internal",
        "--add-host=host.docker.internal:host-gateway",
    ];
    if !uri.is_empty() {
        docker_args.push("-e");
        docker_args.push(pma_env.as_str());
    }
    docker_args.push("phpmyadmin/phpmyadmin");

    task.log(format!("$ docker {}", docker_args.join(" ")));
    let res = exec::run_streaming("docker", docker_args.iter().copied(), |l| {
        task.log(l.to_string())
    })
    .await;
    match res {
        Ok(0) => true,
        Ok(code) => {
            task.log(format!("docker run exited with code {code}"));
            false
        }
        Err(e) => {
            task.log(format!("docker run error: {e}"));
            false
        }
    }
}

#[derive(Deserialize)]
pub struct SetBindReq {
    pub bind: String,
}

pub async fn set_bind(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Json(req): Json<SetBindReq>,
) -> AgentResult<Json<TaskAccepted>> {
    if req.bind != "127.0.0.1" && req.bind != "0.0.0.0" {
        return Err(AgentError::Invalid(
            "bind must be 127.0.0.1 or 0.0.0.0".into(),
        ));
    }

    if slug == "mariadb" {
        return set_mariadb_bind(state, req.bind).await;
    }
    if slug == "postgresql" {
        return set_postgres_bind(state, req.bind).await;
    }

    let svc = web_ui_service(&slug)
        .ok_or_else(|| AgentError::Invalid(format!("bind toggle not supported for {slug}")))?;

    let task = state.tasks.create(&format!("quick-install-bind:{slug}"));
    let task_id = task.id.clone();
    let bind = req.bind.clone();
    let host_port = svc.host_port;

    let preserve_vars: &[&str] = match svc.container_name {
        "phpmyadmin" => &["PMA_ABSOLUTE_URI"],
        "n8n" => &["N8N_HOST", "N8N_PROTOCOL", "WEBHOOK_URL", "N8N_EDITOR_BASE_URL"],
        "pgadmin" => &["PGADMIN_DEFAULT_EMAIL", "PGADMIN_DEFAULT_PASSWORD"],
        _ => &[],
    };
    let mut preserved_env: Vec<String> = Vec::new();
    for var in preserve_vars {
        if let Some(value) = current_docker_env(svc.container_name, var).await {
            preserved_env.push(format!("{var}={value}"));
        }
    }
    let mut pgadmin_new_password: Option<String> = None;
    if svc.container_name == "pgadmin" {
        if !preserved_env.iter().any(|e| e.starts_with("PGADMIN_DEFAULT_EMAIL=")) {
            preserved_env.push(PGADMIN_EMAIL_ARG.to_string());
        }
        if !preserved_env.iter().any(|e| e.starts_with(PGADMIN_PASSWORD_ARG)) {
            let password = random_password();
            preserved_env.push(format!("{PGADMIN_PASSWORD_ARG}{password}"));
            if !pgadmin_data_has_a_login().await {
                pgadmin_new_password = Some(password);
            }
        }
    }

    tokio::spawn(async move {
        task.start();
        task.log(format!(
            "rebinding {} to {}:{}",
            svc.container_name, bind, host_port
        ));

        task.log(format!("$ docker stop {}", svc.container_name));
        let _ = exec::run_streaming("docker", ["stop", svc.container_name], |l| {
            task.log(l.to_string())
        })
        .await;

        task.log(format!("$ docker rm {}", svc.container_name));
        let _ = exec::run_streaming("docker", ["rm", svc.container_name], |l| {
            task.log(l.to_string())
        })
        .await;

        let port_arg = format!("{}:{}:{}", bind, svc.host_port, svc.container_port);
        let mut docker_args: Vec<&str> = vec![
            "run",
            "-d",
            "--name",
            svc.container_name,
            "--restart",
            "unless-stopped",
            "--log-opt",
            DOCKER_LOG_MAX_SIZE,
            "--log-opt",
            DOCKER_LOG_MAX_FILE,
            "-p",
            port_arg.as_str(),
        ];
        docker_args.extend_from_slice(svc.extra_args);
        for env in &preserved_env {
            task.log(format!("preserving {}", loggable_arg(env)));
            docker_args.push("-e");
            docker_args.push(env.as_str());
        }
        docker_args.push(svc.image);
        if let Some(password) = &pgadmin_new_password {
            task.log(format!(
                "there was no pgAdmin container to take the login from: admin@example.com, new password: {password}"
            ));
        }

        let shown: Vec<&str> = docker_args.iter().map(|a| loggable_arg(a)).collect();
        task.log(format!("$ docker {}", shown.join(" ")));
        let res = exec::run_streaming("docker", docker_args.iter().copied(), |l| {
            task.log(l.to_string())
        })
        .await;

        match res {
            Ok(0) => {}
            Ok(code) => {
                task.log(format!("docker run exited with code {code}"));
                task.finish(false);
                return;
            }
            Err(e) => {
                task.log(format!("docker run error: {e}"));
                task.finish(false);
                return;
            }
        }

        if bind == "0.0.0.0" {
            task.log(format!("$ ufw allow {}/tcp", host_port));
            let _ = exec::run_streaming(
                "ufw",
                ["allow", &format!("{}/tcp", host_port)],
                |l| task.log(l.to_string()),
            )
            .await;
        } else {
            task.log(format!("$ ufw delete allow {}/tcp", host_port));
            let _ = exec::run_streaming(
                "ufw",
                ["delete", "allow", &format!("{}/tcp", host_port)],
                |l| task.log(l.to_string()),
            )
            .await;
        }

        if svc.container_name == "phpmyadmin" {
            ensure_mariadb_docker_bridge_bind(&task).await;
        }
        if svc.container_name == "pgadmin" {
            ensure_postgres_docker_bridge_bind(&task).await;
        }

        task.log(format!("rebound to {}:{}", bind, host_port));
        task.finish(true);
    });

    Ok(Json(TaskAccepted { task_id }))
}

const MARIADB_PUBLIC_DROPIN: &str = "# Managed by vps-panel — do not edit by hand.\n# PUBLIC bind: MariaDB listens on every interface. Set via the panel's\n# bind dropdown on the MariaDB quick-install card. Flip back to LOCAL to\n# revert.\n#\n# Security note: anyone with TCP reach to this host on 3306 can attempt\n# auth — make sure every MariaDB user has a strong password and no\n# `'user'@'%'` accounts have weak ones.\n\n[mysqld]\nbind-address = 0.0.0.0\n";

const MARIADB_LOCAL_DROPIN: &str = "# Managed by vps-panel — do not edit by hand.\n# LOCAL bind on a server without the docker bridge: loopback only. Installing\n# phpMyAdmin (or touching its settings) adds the bridge address again.\n\n[mysqld]\nbind-address = 127.0.0.1\n";

async fn set_mariadb_bind(
    state: AppState,
    bind: String,
) -> AgentResult<Json<TaskAccepted>> {
    let task = state.tasks.create("quick-install-bind:mariadb");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        let want = if bind == "0.0.0.0" {
            MARIADB_PUBLIC_DROPIN
        } else if docker_bridge_gateway_present().await {
            MARIADB_DOCKER_DROPIN
        } else {
            MARIADB_LOCAL_DROPIN
        };
        let current = tokio::fs::read_to_string(MARIADB_DOCKER_DROPIN_PATH).await.ok();
        let changed = current.as_deref() != Some(want);
        if !restart_needed(changed, current_system_db_bind(3306).await.as_deref(), &bind) {
            task.log(format!(
                "{MARIADB_DOCKER_DROPIN_PATH} already up to date for bind={bind} - no mariadb restart needed"
            ));
            sync_mariadb_docker_ordering_logged(&task).await;
        } else {
            task.log(if changed {
                format!("rewriting {MARIADB_DOCKER_DROPIN_PATH} for bind={bind}")
            } else {
                "MariaDB does not listen where this setting says; restarting it".to_string()
            });
            if !restart_mariadb_with(&task, current.as_deref(), want, &bind).await {
                task.log("MariaDB's address was not changed. Firewall left unchanged.".to_string());
                task.finish(false);
                return;
            }
        }

        if bind == "0.0.0.0" {
            task.log("$ ufw allow 3306/tcp".to_string());
            let _ = exec::run_streaming("ufw", ["allow", "3306/tcp"], |l| {
                task.log(l.to_string())
            })
            .await;
        } else {
            task.log("$ ufw delete allow 3306/tcp".to_string());
            let _ = exec::run_streaming(
                "ufw",
                ["delete", "allow", "3306/tcp"],
                |l| task.log(l.to_string()),
            )
            .await;
            task.log("$ ufw allow in on docker0 to any port 3306 proto tcp".to_string());
            let _ = exec::run_streaming(
                "ufw",
                [
                    "allow", "in", "on", "docker0", "to", "any", "port", "3306",
                    "proto", "tcp",
                ],
                |l| task.log(l.to_string()),
            )
            .await;
        }

        task.log(format!("MariaDB bind set to {bind}"));
        task.finish(true);
    });

    Ok(Json(TaskAccepted { task_id }))
}

fn restart_needed(changed: bool, listening: Option<&str>, wanted: &str) -> bool {
    changed || listening != Some(wanted)
}

const PG_HBA_MARKER: &str = "# vps-panel:public-bind";
const PG_HBA_PUBLIC_LINE: &str = "host    all             all             0.0.0.0/0               scram-sha-256";

const PG_HBA_BRIDGE_MARKER: &str = "# vps-panel:docker-bridge";
const PG_HBA_BRIDGE_LINE: &str = "host    all             all             172.17.0.0/16           scram-sha-256";

async fn detect_postgres_version() -> Option<String> {
    let mut rd = tokio::fs::read_dir("/etc/postgresql").await.ok()?;
    let mut versions: Vec<u32> = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Ok(v) = name.parse::<u32>() {
            if entry.path().join("main").join("postgresql.conf").exists() {
                versions.push(v);
            }
        }
    }
    versions.sort();
    versions.last().map(|v| v.to_string())
}

#[cfg(unix)]
fn postgres_uid_gid() -> Option<(u32, u32)> {
    use nix::unistd::User;
    User::from_name("postgres")
        .ok()
        .flatten()
        .map(|u| (u.uid.as_raw(), u.gid.as_raw()))
}

#[cfg(not(unix))]
fn postgres_uid_gid() -> Option<(u32, u32)> {
    None
}

fn chown_postgres_config(task: &crate::ipc::tasks::TaskHandle, path: &str) {
    match postgres_uid_gid() {
        Some((uid, gid)) => {
            if let Err(e) =
                crate::fs_atomic::chown_blocking(std::path::Path::new(path), uid, gid)
            {
                task.log(format!("warning: could not chown {path} to postgres: {e}"));
            }
        }
        None => task.log(format!(
            "warning: user 'postgres' not found; left {path} root-owned (cluster may fail to start)"
        )),
    }
}

async fn restore_postgres_config(
    task: &crate::ipc::tasks::TaskHandle,
    path: &str,
    content: &str,
    mode: u32,
) {
    match crate::fs_atomic::write(std::path::Path::new(path), content.as_bytes(), mode).await {
        Ok(()) => chown_postgres_config(task, path),
        Err(e) => task.log(format!("could not put {path} back: {e}")),
    }
}

async fn postgres_is_ready() -> bool {
    for attempt in 0..10 {
        if exec::run("pg_isready", ["-q"]).await.is_ok() {
            return true;
        }
        if attempt < 9 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    false
}

fn upsert_listen_addresses(content: &str, value: &str) -> String {
    let mut found = false;
    let mut out = String::with_capacity(content.len() + 64);
    for line in content.lines() {
        let stripped = line.trim_start_matches([' ', '\t', '#']);
        let is_match = stripped
            .strip_prefix("listen_addresses")
            .map(|rest| rest.trim_start().starts_with('='))
            .unwrap_or(false);
        if is_match {
            if !found {
                out.push_str(&format!("listen_addresses = '{value}'\n"));
                found = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !found {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("listen_addresses = '{value}'\n"));
    }
    out
}

fn ensure_public_hba(content: &str) -> String {
    if content.lines().any(|l| l.trim() == PG_HBA_MARKER) {
        return content.to_string();
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(PG_HBA_MARKER);
    out.push('\n');
    out.push_str(PG_HBA_PUBLIC_LINE);
    out.push('\n');
    out
}

fn remove_public_hba(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut skip_next = false;
    for line in content.lines() {
        if skip_next {
            skip_next = false;
            if line.trim_start().starts_with("host") {
                continue;
            }
        }
        if line.trim() == PG_HBA_MARKER {
            skip_next = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn ensure_bridge_hba(content: &str) -> String {
    if content.lines().any(|l| l.trim() == PG_HBA_BRIDGE_MARKER) {
        return content.to_string();
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(PG_HBA_BRIDGE_MARKER);
    out.push('\n');
    out.push_str(PG_HBA_BRIDGE_LINE);
    out.push('\n');
    out
}

fn active_listen_addresses(content: &str) -> Option<String> {
    let mut active_val: Option<String> = None;
    for line in content.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("listen_addresses") {
            if let Some(rest) = rest.trim_start().strip_prefix('=') {
                let v = rest.trim().trim_start_matches(['\'', '"']);
                let v = v.split(['\'', '"', '#']).next().unwrap_or("").trim();
                active_val = Some(v.to_string());
            }
        }
    }
    active_val
}

fn ensure_listen_includes_bridge(content: &str) -> String {
    let active_val = active_listen_addresses(content);
    if let Some(v) = &active_val {
        if v == "*" || v.split(',').any(|p| p.trim() == "172.17.0.1") {
            return content.to_string();
        }
    }
    let base = match active_val.as_deref() {
        Some(v) if !v.is_empty() => v,
        _ => "localhost",
    };
    upsert_listen_addresses(content, &format!("{base},172.17.0.1"))
}

async fn docker_bridge_gateway_present() -> bool {
    let out = Command::new("ip")
        .args(["-o", "-4", "addr", "show"])
        .stdin(Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => {
            String::from_utf8_lossy(&o.stdout).contains("172.17.0.1/")
        }
        _ => false,
    }
}

async fn ensure_postgres_docker_bridge_bind(task: &crate::ipc::tasks::TaskHandle) {
    if !docker_bridge_gateway_present().await {
        task.log(
            "docker0 bridge (172.17.0.1) not present — skipping Postgres bridge bind".to_string(),
        );
        return;
    }
    let version = match detect_postgres_version().await {
        Some(v) => v,
        None => {
            task.log(
                "pgAdmin installed but no PostgreSQL cluster found under /etc/postgresql/ — install PostgreSQL from the Databases page, then pgAdmin can reach it at host.docker.internal:5432".to_string(),
            );
            return;
        }
    };
    task.log(format!(
        "wiring PostgreSQL {version} for the docker bridge so pgAdmin can reach it"
    ));

    let pgconf_path = format!("/etc/postgresql/{version}/main/postgresql.conf");
    let hba_path = format!("/etc/postgresql/{version}/main/pg_hba.conf");
    let mut restart = false;

    match tokio::fs::read_to_string(&pgconf_path).await {
        Ok(pgconf) => {
            let new_pgconf = ensure_listen_includes_bridge(&pgconf);
            if new_pgconf != pgconf {
                task.log(format!(
                    "{pgconf_path}: listen_addresses now includes 172.17.0.1 (docker bridge)"
                ));
                if let Err(e) = crate::fs_atomic::write(
                    std::path::Path::new(&pgconf_path),
                    new_pgconf.as_bytes(),
                    0o644,
                )
                .await
                {
                    task.log(format!(
                        "failed to write {pgconf_path}: {e} — pgAdmin will not reach Postgres"
                    ));
                } else {
                    chown_postgres_config(task, &pgconf_path);
                    restart = true;
                }
            } else {
                task.log(format!(
                    "{pgconf_path}: listen_addresses already covers the bridge"
                ));
            }
        }
        Err(e) => task.log(format!("could not read {pgconf_path}: {e}")),
    }

    match tokio::fs::read_to_string(&hba_path).await {
        Ok(hba) => {
            let new_hba = ensure_bridge_hba(&hba);
            if new_hba != hba {
                task.log(format!(
                    "{hba_path}: trusting docker subnet 172.17.0.0/16 (scram-sha-256)"
                ));
                if let Err(e) = crate::fs_atomic::write(
                    std::path::Path::new(&hba_path),
                    new_hba.as_bytes(),
                    0o640,
                )
                .await
                {
                    task.log(format!(
                        "failed to write {hba_path}: {e} — pgAdmin auth will fail"
                    ));
                } else {
                    chown_postgres_config(task, &hba_path);
                    restart = true;
                }
            } else {
                task.log(format!("{hba_path}: docker-bridge rule already present"));
            }
        }
        Err(e) => task.log(format!("could not read {hba_path}: {e}")),
    }

    sync_postgres_docker_ordering_logged(task).await;
    if restart {
        task.log("$ systemctl restart postgresql".to_string());
        let res = exec::run_streaming("systemctl", ["restart", "postgresql"], |l| {
            task.log(l.to_string())
        })
        .await;
        match res {
            Ok(0) => task.log("postgresql restarted; bridge bind active".to_string()),
            Ok(code) => task.log(format!("systemctl restart postgresql exited with code {code}")),
            Err(e) => task.log(format!("systemctl restart postgresql error: {e}")),
        }
    }

    task.log("$ ufw allow in on docker0 to any port 5432 proto tcp".to_string());
    let ufw_res = exec::run_streaming(
        "ufw",
        [
            "allow", "in", "on", "docker0", "to", "any", "port", "5432", "proto", "tcp",
        ],
        |l| task.log(l.to_string()),
    )
    .await;
    match ufw_res {
        Ok(0) => task.log("UFW: docker0 → 5432 rule in place".to_string()),
        Ok(code) => task.log(format!(
            "ufw allow exited with code {code} — pgAdmin may still time out connecting to Postgres"
        )),
        Err(e) => task.log(format!(
            "ufw allow error: {e} — pgAdmin may still time out connecting to Postgres"
        )),
    }
}

async fn set_postgres_bind(
    state: AppState,
    bind: String,
) -> AgentResult<Json<TaskAccepted>> {
    let task = state.tasks.create("quick-install-bind:postgresql");
    let task_id = task.id.clone();

    tokio::spawn(async move {
        task.start();
        let version = match detect_postgres_version().await {
            Some(v) => v,
            None => {
                task.log(
                    "could not detect PostgreSQL version under /etc/postgresql/ — is the engine actually installed?"
                        .to_string(),
                );
                task.finish(false);
                return;
            }
        };
        task.log(format!("detected PostgreSQL version {version}"));

        let pgconf_path = format!("/etc/postgresql/{version}/main/postgresql.conf");
        let hba_path = format!("/etc/postgresql/{version}/main/pg_hba.conf");
        let want_listen = if bind == "0.0.0.0" { "*" } else { "localhost" };

        let pgconf = match tokio::fs::read_to_string(&pgconf_path).await {
            Ok(s) => s,
            Err(e) => {
                task.log(format!("could not read {pgconf_path}: {e}"));
                task.finish(false);
                return;
            }
        };
        let new_pgconf = upsert_listen_addresses(&pgconf, want_listen);
        let pg_changed = new_pgconf != pgconf;
        if pg_changed {
            task.log(format!(
                "updating {pgconf_path}: listen_addresses = '{want_listen}'"
            ));
            if let Err(e) = crate::fs_atomic::write(
                std::path::Path::new(&pgconf_path),
                new_pgconf.as_bytes(),
                0o644,
            )
            .await
            {
                task.log(format!("failed to write {pgconf_path}: {e}"));
                task.finish(false);
                return;
            }
            chown_postgres_config(&task, &pgconf_path);
        } else {
            task.log(format!(
                "{pgconf_path} already up to date for bind={bind}"
            ));
        }

        let hba = match tokio::fs::read_to_string(&hba_path).await {
            Ok(s) => s,
            Err(e) => {
                task.log(format!("could not read {hba_path}: {e}"));
                if pg_changed {
                    restore_postgres_config(&task, &pgconf_path, &pgconf, 0o644).await;
                }
                task.finish(false);
                return;
            }
        };
        let new_hba = if bind == "0.0.0.0" {
            ensure_public_hba(&hba)
        } else {
            remove_public_hba(&hba)
        };
        let hba_changed = new_hba != hba;
        if hba_changed {
            task.log(format!(
                "updating {hba_path}: {} panel-managed host-all-0.0.0.0/0 rule",
                if bind == "0.0.0.0" { "adding" } else { "removing" }
            ));
            if let Err(e) = crate::fs_atomic::write(
                std::path::Path::new(&hba_path),
                new_hba.as_bytes(),
                0o640,
            )
            .await
            {
                task.log(format!("failed to write {hba_path}: {e}"));
                if pg_changed {
                    restore_postgres_config(&task, &pgconf_path, &pgconf, 0o644).await;
                }
                task.finish(false);
                return;
            }
            chown_postgres_config(&task, &hba_path);
        } else {
            task.log(format!("{hba_path} already up to date for bind={bind}"));
        }

        let changed = pg_changed || hba_changed;
        if restart_needed(changed, current_system_db_bind(5432).await.as_deref(), &bind) {
            if !changed {
                task.log("PostgreSQL does not listen where this setting says; restarting it".to_string());
            }
            sync_postgres_docker_ordering_logged(&task).await;
            let mut applied = false;
            if restart_logged(&task, "postgresql").await {
                if !postgres_is_ready().await {
                    task.log(
                        "PostgreSQL did not come back after the restart. Its log is in \
                         /var/log/postgresql."
                            .to_string(),
                    );
                } else {
                    let now = current_system_db_bind(5432).await;
                    applied = now.as_deref() == Some(bind.as_str());
                    if !applied {
                        task.log(listener_mismatch("PostgreSQL", now.as_deref()));
                    }
                }
            }
            if !applied {
                if changed {
                    task.log("putting the previous PostgreSQL address setting back".to_string());
                    if pg_changed {
                        restore_postgres_config(&task, &pgconf_path, &pgconf, 0o644).await;
                    }
                    if hba_changed {
                        restore_postgres_config(&task, &hba_path, &hba, 0o640).await;
                    }
                    sync_postgres_docker_ordering_logged(&task).await;
                    if restart_logged(&task, "postgresql").await && postgres_is_ready().await {
                        task.log("PostgreSQL runs again with its previous address setting".to_string());
                    }
                }
                task.log("PostgreSQL's address was not changed. Firewall left unchanged.".to_string());
                task.finish(false);
                return;
            }
        }

        if bind == "0.0.0.0" {
            task.log("$ ufw allow 5432/tcp".to_string());
            let _ = exec::run_streaming("ufw", ["allow", "5432/tcp"], |l| {
                task.log(l.to_string())
            })
            .await;
        } else {
            task.log("$ ufw delete allow 5432/tcp".to_string());
            let _ = exec::run_streaming(
                "ufw",
                ["delete", "allow", "5432/tcp"],
                |l| task.log(l.to_string()),
            )
            .await;
            ensure_postgres_docker_bridge_bind(&task).await;
        }

        task.log(format!("PostgreSQL bind set to {bind}"));
        task.finish(true);
    });

    Ok(Json(TaskAccepted { task_id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_bridge_appends_to_commented_default() {
        let input = "#listen_addresses = 'localhost'\t\t# comment\nport = 5432\n";
        let out = ensure_listen_includes_bridge(input);
        assert!(out.contains("listen_addresses = 'localhost,172.17.0.1'"));
        assert!(out.contains("port = 5432"));
    }

    #[test]
    fn listen_bridge_appends_to_active_localhost() {
        let input = "listen_addresses = 'localhost'\n";
        let out = ensure_listen_includes_bridge(input);
        assert_eq!(out, "listen_addresses = 'localhost,172.17.0.1'\n");
    }

    #[test]
    fn listen_bridge_preserves_custom_bind() {
        let input = "listen_addresses = '10.0.0.5'\n";
        let out = ensure_listen_includes_bridge(input);
        assert_eq!(out, "listen_addresses = '10.0.0.5,172.17.0.1'\n");
    }

    #[test]
    fn listen_bridge_noop_on_wildcard() {
        let input = "listen_addresses = '*'\n";
        assert_eq!(ensure_listen_includes_bridge(input), input);
    }

    #[test]
    fn listen_bridge_idempotent() {
        let input = "listen_addresses = 'localhost,172.17.0.1'\n";
        assert_eq!(ensure_listen_includes_bridge(input), input);
    }

    #[test]
    fn bridge_hba_appends_once_and_is_idempotent() {
        let base = "local all all peer\nhost all all 127.0.0.1/32 scram-sha-256\n";
        let once = ensure_bridge_hba(base);
        assert!(once.contains(PG_HBA_BRIDGE_MARKER));
        assert!(once.contains("172.17.0.0/16"));
        assert!(once.contains("local all all peer"));
        let twice = ensure_bridge_hba(&once);
        assert_eq!(once, twice);
        assert_eq!(twice.matches(PG_HBA_BRIDGE_MARKER).count(), 1);
    }

    #[test]
    fn bridge_hba_independent_of_public_marker() {
        let with_public = ensure_public_hba("local all all peer\n");
        let with_both = ensure_bridge_hba(&with_public);
        assert!(with_both.contains(PG_HBA_MARKER));
        assert!(with_both.contains(PG_HBA_BRIDGE_MARKER));
        let after_local = remove_public_hba(&with_both);
        assert!(!after_local.contains(PG_HBA_MARKER));
        assert!(after_local.contains(PG_HBA_BRIDGE_MARKER));
    }

    #[test]
    fn upsert_listen_replaces_commented_default() {
        let input = "#listen_addresses = 'localhost'\t\t# comment\nport = 5432\n";
        let out = upsert_listen_addresses(input, "*");
        assert_eq!(out, "listen_addresses = '*'\nport = 5432\n");
    }

    #[test]
    fn upsert_listen_collapses_duplicate_lines() {
        let input = "listen_addresses = '*'\nport = 5432\nlisten_addresses = 'localhost,172.17.0.1'\n";
        let out = upsert_listen_addresses(input, "*");
        assert_eq!(out, "listen_addresses = '*'\nport = 5432\n");
        assert_eq!(out.matches("listen_addresses").count(), 1);
    }

    #[test]
    fn upsert_listen_drops_trailing_commented_duplicate() {
        let input = "listen_addresses = 'localhost'\n#listen_addresses = '*'\n";
        let out = upsert_listen_addresses(input, "localhost");
        assert_eq!(out, "listen_addresses = 'localhost'\n");
    }

    #[test]
    fn upsert_listen_appends_when_absent() {
        let input = "port = 5432\n";
        let out = upsert_listen_addresses(input, "*");
        assert_eq!(out, "port = 5432\nlisten_addresses = '*'\n");
    }

    #[test]
    fn pgadmin_is_not_installed_with_a_fixed_password() {
        let fixed = |args: &[&str]| args.iter().any(|a| a.contains("changeme"));
        assert!(!PGADMIN.iter().any(|step| fixed(step)));
        assert!(!fixed(PGADMIN_SERVICE.extra_args));
        assert!(PGADMIN.iter().any(|step| step.contains(&PGADMIN_PASSWORD_ARG)));
        assert!(PGADMIN.iter().any(|step| step.contains(&PGADMIN_EMAIL_ARG)));
        let (a, b) = (random_password(), random_password());
        assert_ne!(a, b);
        assert!(a.len() >= 32 && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{a}");
        assert_eq!(loggable_arg(&format!("{PGADMIN_PASSWORD_ARG}{a}")), "PGADMIN_DEFAULT_PASSWORD=(not shown)");
        assert_eq!(loggable_arg(PGADMIN_EMAIL_ARG), PGADMIN_EMAIL_ARG);
        assert_eq!(loggable_arg("-p"), "-p");
    }

    #[test]
    fn mariadb_waits_for_docker_only_while_it_binds_the_bridge_address() {
        assert!(mariadb_bind_lists_bridge(MARIADB_DOCKER_DROPIN));
        assert!(!mariadb_bind_lists_bridge(MARIADB_PUBLIC_DROPIN));
        assert!(!mariadb_bind_lists_bridge(MARIADB_LOCAL_DROPIN));
        assert!(!mariadb_bind_lists_bridge(""));
        assert!(mariadb_bind_lists_bridge("[mysqld]\nbind_address=172.17.0.1 , 127.0.0.1\n"));
        assert!(!mariadb_bind_lists_bridge("# bind-address = 127.0.0.1,172.17.0.1\n[mysqld]\nbind-address = 0.0.0.0\n"));
        assert!(!mariadb_bind_lists_bridge("[mysqld]\nbind-address = 172.17.0.10\n"));

        assert!(MARIADB_UNIT_DROPIN.contains("\nAfter=docker.service\n"));
        assert!(!MARIADB_UNIT_DROPIN.contains("\nRequires=") && !MARIADB_UNIT_DROPIN.contains("\nWants="));
        assert!(MARIADB_UNIT_DROPIN.contains("\nRestart=on-failure\n"));
        assert!(MARIADB_UNIT_DROPIN.contains("\nStartLimitBurst="));
        let unit_at = MARIADB_UNIT_DROPIN.find("[Unit]").unwrap();
        let service_at = MARIADB_UNIT_DROPIN.find("[Service]").unwrap();
        let after_at = MARIADB_UNIT_DROPIN.find("\nAfter=").unwrap();
        let restart_at = MARIADB_UNIT_DROPIN.find("\nRestart=").unwrap();
        assert!(unit_at < after_at && after_at < service_at && service_at < restart_at);
    }

    #[test]
    fn postgres_waits_for_docker_only_while_it_lists_the_bridge_address() {
        assert!(postgres_lists_bridge("listen_addresses = 'localhost,172.17.0.1'\n"));
        assert!(postgres_lists_bridge("listen_addresses='172.17.0.1 , localhost' # both\n"));
        assert!(!postgres_lists_bridge("listen_addresses = '*'\n"));
        assert!(!postgres_lists_bridge("#listen_addresses = 'localhost,172.17.0.1'\n"));
        assert!(!postgres_lists_bridge("listen_addresses = '172.17.0.10'\n"));
        assert!(!postgres_lists_bridge(""));
        assert!(POSTGRES_UNIT_DROPIN.contains("\nAfter=docker.service\n"));
        assert!(!POSTGRES_UNIT_DROPIN.contains("\nRequires=") && !POSTGRES_UNIT_DROPIN.contains("\nWants="));
        assert!(!POSTGRES_UNIT_DROPIN.contains("[Service]"));
    }

    #[test]
    fn a_database_is_restarted_when_it_does_not_listen_as_set() {
        assert!(!restart_needed(false, Some("127.0.0.1"), "127.0.0.1"));
        assert!(!restart_needed(false, Some("0.0.0.0"), "0.0.0.0"));
        assert!(restart_needed(false, None, "127.0.0.1"));
        assert!(restart_needed(false, Some("127.0.0.1"), "0.0.0.0"));
        assert!(restart_needed(true, Some("127.0.0.1"), "127.0.0.1"));
    }

    #[test]
    fn docker_bind_comes_from_the_binding_with_that_host_port() {
        assert_eq!(parse_docker_bind("ip=127.0.0.1;").as_deref(), Some("127.0.0.1"));
        assert_eq!(parse_docker_bind("ip=;").as_deref(), Some("0.0.0.0"));
        assert_eq!(parse_docker_bind("ip=0.0.0.0;").as_deref(), Some("0.0.0.0"));
        assert_eq!(parse_docker_bind(""), None);
        assert_eq!(parse_docker_bind("\n"), None);
    }
}

pub(crate) const UNINSTALL_REFUSED: &[(&str, &str)] = &[
    ("mariadb", "the panel keeps its mail and DNS data in MariaDB"),
    ("nginx", "the panel itself is served by nginx"),
];

pub(crate) fn uninstall_refusal(slug: &str) -> Option<String> {
    if lookup(slug).is_none() {
        return Some(format!("unknown package: {slug}"));
    }
    UNINSTALL_REFUSED
        .iter()
        .find(|(s, _)| *s == slug)
        .map(|(s, why)| format!("{s} cannot be uninstalled: {why}"))
}

fn uninstall_containers(slug: &str) -> Option<(&'static str, &'static [&'static str])> {
    match slug {
        "qdrant" => Some(("qdrant", &["qdrant_storage"])),
        "pgadmin" => Some(("pgadmin", &["pgadmin_data"])),
        "phpmyadmin" => Some(("phpmyadmin", &[])),
        "roundcube" => Some(("roundcube", &["roundcube_db", "roundcube_config"])),
        "n8n" => Some(("n8n", &["n8n_data"])),
        _ => None,
    }
}

async fn installed_packages(pattern: &str) -> Vec<String> {
    let out = match exec::run("dpkg-query", ["-W", "-f", "${Package} ${Status}\\n", pattern]).await {
        Ok(o) => o.stdout,
        Err(_) => return Vec::new(),
    };
    out.lines()
        .filter(|l| l.ends_with(" installed"))
        .filter_map(|l| l.split_whitespace().next().map(String::from))
        .collect()
}

async fn purge_packages(pkgs: &[String], log: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    if pkgs.is_empty() {
        log("  no packages to remove".into());
        return Ok(());
    }
    log(format!("  $ apt-get purge -y {}", pkgs.join(" ")));
    let mut args: Vec<&str> = vec!["purge", "-y"];
    args.extend(pkgs.iter().map(|s| s.as_str()));
    exec::run_envs("apt-get", args, [("DEBIAN_FRONTEND", "noninteractive")])
        .await
        .map_err(|e| e.to_string())?;
    let _ = exec::run_envs("apt-get", ["autoremove", "-y"], [("DEBIAN_FRONTEND", "noninteractive")]).await;
    Ok(())
}

async fn containers_on_disk() -> usize {
    let mut n = 0;
    if let Ok(mut rd) = tokio::fs::read_dir("/var/lib/docker/containers").await {
        while let Ok(Some(_)) = rd.next_entry().await {
            n += 1;
        }
    }
    n
}

pub(crate) async fn uninstall(slug: &str, log: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    if let Some(why) = uninstall_refusal(slug) {
        return Err(why);
    }
    if let Some((container, volumes)) = uninstall_containers(slug) {
        log(format!("  $ docker rm -f {container}"));
        let _ = exec::run("docker", ["rm", "-f", container]).await;
        for v in volumes {
            log(format!("  $ docker volume rm {v}"));
            let _ = exec::run("docker", ["volume", "rm", v]).await;
        }
        return Ok(());
    }
    match slug {
        "redis" => {
            let _ = exec::run("systemctl", ["stop", "redis-server"]).await;
            purge_packages(&installed_packages("redis*").await, log).await?;
            let _ = tokio::fs::remove_dir_all("/var/lib/redis").await;
            Ok(())
        }
        "pgvector" => purge_packages(&installed_packages("postgresql-*-pgvector").await, log).await,
        "postgresql" => {
            let _ = exec::run("systemctl", ["stop", "postgresql"]).await;
            purge_packages(&installed_packages("postgresql*").await, log).await?;
            let _ = tokio::fs::remove_dir_all("/var/lib/postgresql").await;
            let _ = tokio::fs::remove_dir_all("/etc/postgresql").await;
            ensure_postgres_docker_ordering().await;
            Ok(())
        }
        "docker" => {
            let count = match exec::run("docker", ["ps", "-aq"]).await {
                Ok(o) => o.stdout.lines().filter(|l| !l.trim().is_empty()).count(),
                Err(_) => containers_on_disk().await,
            };
            if count > 0 {
                return Err(format!(
                    "{count} container(s) still exist; remove the Docker apps and Docker one-click installs first"
                ));
            }
            let _ = exec::run("systemctl", ["stop", "docker.socket", "docker", "containerd"]).await;
            let mut pkgs = installed_packages("docker*").await;
            pkgs.extend(installed_packages("containerd*").await);
            purge_packages(&pkgs, log).await?;
            let _ = tokio::fs::remove_dir_all("/var/lib/docker").await;
            let _ = tokio::fs::remove_dir_all("/var/lib/containerd").await;
            Ok(())
        }
        "tailscale" => {
            log("  $ tailscale logout".into());
            let _ = exec::run("tailscale", ["logout"]).await;
            let _ = exec::run("systemctl", ["stop", "tailscaled"]).await;
            purge_packages(&installed_packages("tailscale*").await, log).await?;
            let _ = tokio::fs::remove_dir_all("/var/lib/tailscale").await;
            let _ = tokio::fs::remove_file("/etc/sysctl.d/99-vps-panel-tailscale.conf").await;
            Ok(())
        }
        other => Err(format!("{other} has no uninstall step")),
    }
}
