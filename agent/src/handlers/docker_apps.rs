use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::apps::{self, AfterUpdate, CreateApp, EnvKv, PreviousVersion, Readiness, VPS_APP_PREFIX};
use crate::handlers::app_git;
use crate::handlers::quick_install::{DOCKER_LOG_MAX_FILE, DOCKER_LOG_MAX_SIZE};
use crate::ipc::tasks::TaskHandle;
use crate::validate::validate_name;
use axum::{
    extract::{Path, Query},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::time::Duration;

const APPS_ETC_DIR: &str = "/etc/vps-panel/apps";
const DOCKER_CANDIDATES: &[&str] = &["/usr/bin/docker", "/usr/local/bin/docker"];
const MAX_VOLUMES: usize = 10;
const PIDS_LIMIT: u32 = 4096;
const START_WAIT_SECS: u64 = 90;
const REGISTRY_TIMEOUT_SECS: u64 = 10;
const APPS_BASE_DIR: &str = "/srv/apps";
pub(crate) const BUILD_TIMEOUT_SECS: u64 = 30 * 60;
const MAX_BUILD_ARGS: usize = 50;
const COMMIT_LABEL: &str = "vps-panel.commit";

fn default_memory_mb() -> u32 {
    1024
}

fn default_cpus() -> f64 {
    1.0
}

fn default_context() -> String {
    ".".into()
}

fn default_dockerfile() -> String {
    "Dockerfile".into()
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct BuildSpec {
    #[serde(default = "default_context")]
    pub context: String,
    #[serde(default = "default_dockerfile")]
    pub dockerfile: String,
    #[serde(default)]
    pub args: Vec<EnvKv>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct DockerSpec {
    #[serde(default)]
    pub image: String,
    pub container_port: u16,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u32,
    #[serde(default = "default_cpus")]
    pub cpus: f64,
    #[serde(default)]
    pub build: Option<BuildSpec>,
}

pub fn config_path(name: &str) -> PathBuf {
    PathBuf::from(format!("{APPS_ETC_DIR}/{name}.docker.json"))
}

pub fn is_docker_app(name: &str) -> bool {
    config_path(name).is_file()
}

pub async fn read_config(name: &str) -> Option<DockerSpec> {
    let body = tokio::fs::read_to_string(config_path(name)).await.ok()?;
    serde_json::from_str(&body).ok()
}

fn container_name(name: &str) -> String {
    format!("{VPS_APP_PREFIX}{name}")
}

fn current_tag(name: &str) -> String {
    format!("{VPS_APP_PREFIX}{name}:current")
}

fn previous_tag(name: &str) -> String {
    format!("{VPS_APP_PREFIX}{name}:previous")
}

fn build_tag(name: &str) -> String {
    format!("{VPS_APP_PREFIX}{name}:build")
}

pub fn source_dir(name: &str) -> String {
    format!("{APPS_BASE_DIR}/{name}")
}

fn unit_name(name: &str) -> String {
    format!("{VPS_APP_PREFIX}{name}.service")
}

fn volume_slug(path: &str) -> String {
    let mut out = String::new();
    for ch in path.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

pub fn volume_name(app: &str, path: &str) -> String {
    format!("{VPS_APP_PREFIX}{app}-{}", volume_slug(path))
}

async fn volume_owner(volume: &str) -> Option<String> {
    let out = exec::run("docker", ["volume", "inspect", "-f", "{{index .Labels \"vps-panel.app\"}}", volume])
        .await
        .ok()?;
    let owner = out.stdout.trim();
    Some(if owner == "<no value>" { String::new() } else { owner.to_string() })
}

pub fn normalize_spec(mut spec: DockerSpec) -> DockerSpec {
    spec.image = spec.image.trim().to_string();
    if let Some(b) = spec.build.as_mut() {
        let tidy = |p: &str| {
            let p = p.trim().trim_end_matches('/');
            let p = p.strip_prefix("./").unwrap_or(p);
            p.to_string()
        };
        b.context = tidy(&b.context);
        if b.context.is_empty() {
            b.context = default_context();
        }
        b.dockerfile = tidy(&b.dockerfile);
        if b.dockerfile.is_empty() {
            b.dockerfile = default_dockerfile();
        }
        b.args.retain(|kv| !kv.key.trim().is_empty());
        for kv in b.args.iter_mut() {
            kv.key = kv.key.trim().to_string();
        }
    }
    let mut volumes: Vec<String> = Vec::new();
    for v in &spec.volumes {
        let v = v.trim();
        let v = if v.len() > 1 { v.trim_end_matches('/') } else { v };
        if !v.is_empty() && !volumes.iter().any(|x| x == v) {
            volumes.push(v.to_string());
        }
    }
    spec.volumes = volumes;
    spec
}

pub fn validate_spec(spec: &DockerSpec) -> AgentResult<()> {
    match &spec.build {
        Some(build) => {
            if !spec.image.is_empty() {
                return Err(AgentError::Invalid(
                    "give an image or a build from Git, not both".into(),
                ));
            }
            validate_build(build)?;
        }
        None => validate_image(&spec.image)?,
    }
    if spec.memory_mb != 0 && !(64..=1_048_576).contains(&spec.memory_mb) {
        return Err(AgentError::Invalid(
            "memory limit must be 0 (none) or 64-1048576 MB".into(),
        ));
    }
    if !spec.cpus.is_finite() || spec.cpus < 0.0 || (spec.cpus > 0.0 && spec.cpus < 0.1) {
        return Err(AgentError::Invalid("CPU limit must be 0 (none) or at least 0.1".into()));
    }
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    if spec.cpus > cores {
        return Err(AgentError::Invalid(format!(
            "CPU limit is {}, but this server has {cores} CPU(s)",
            spec.cpus
        )));
    }
    if spec.volumes.len() > MAX_VOLUMES {
        return Err(AgentError::Invalid(format!("at most {MAX_VOLUMES} folders to keep")));
    }
    let mut slugs = std::collections::HashSet::new();
    for v in &spec.volumes {
        validate_volume_path(v)?;
        if !slugs.insert(volume_slug(v)) {
            return Err(AgentError::Invalid(format!(
                "folder {v:?} maps to the same volume name as another folder in the list"
            )));
        }
    }
    Ok(())
}

pub fn require_port(spec: &DockerSpec) -> AgentResult<()> {
    if spec.container_port == 0 {
        return Err(AgentError::Invalid(
            "enter the port the app listens on inside the container".into(),
        ));
    }
    Ok(())
}

fn validate_build(build: &BuildSpec) -> AgentResult<()> {
    if build.context != "." {
        validate_repo_path(&build.context, "build folder")?;
    }
    validate_repo_path(&build.dockerfile, "Dockerfile")?;
    if build.args.len() > MAX_BUILD_ARGS {
        return Err(AgentError::Invalid(format!("at most {MAX_BUILD_ARGS} build variables")));
    }
    for kv in &build.args {
        if !apps::is_valid_env_key(&kv.key) {
            return Err(AgentError::Invalid(format!(
                "invalid build variable {:?}: must match [A-Za-z_][A-Za-z0-9_]*",
                kv.key
            )));
        }
        if kv.value.contains('\0') {
            return Err(AgentError::Invalid(format!("build variable {} has a NUL byte", kv.key)));
        }
    }
    Ok(())
}

fn validate_repo_path(p: &str, what: &str) -> AgentResult<()> {
    let bad = |why: &str| AgentError::Invalid(format!("{what} {p:?} {why}"));
    if p.is_empty() || p.len() > 200 {
        return Err(bad("must be 1-200 characters"));
    }
    if p.starts_with('/') || p.starts_with('-') {
        return Err(bad("must be a path inside the repository, like apps/web"));
    }
    if !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) {
        return Err(bad("may only use letters, digits and / . _ -"));
    }
    if p.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(bad("must not contain empty, . or .. segments"));
    }
    Ok(())
}

fn validate_volume_path(p: &str) -> AgentResult<()> {
    let bad = |why: &str| AgentError::Invalid(format!("folder {p:?} {why}"));
    if !p.starts_with('/') || p == "/" {
        return Err(bad("must be an absolute folder inside the container, like /app/data"));
    }
    if p.len() > 200 {
        return Err(bad("is longer than 200 characters"));
    }
    if !p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) {
        return Err(bad("may only use letters, digits and / . _ -"));
    }
    if p[1..].split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(bad("must not contain empty, . or .. segments"));
    }
    if volume_slug(p).is_empty() {
        return Err(bad("needs at least one letter or digit"));
    }
    Ok(())
}

pub fn validate_image(image: &str) -> AgentResult<()> {
    let bad = || {
        AgentError::Invalid(format!(
            "{image:?} is not an image name like nginx:1.27, louislam/uptime-kuma:1 or ghcr.io/owner/app:tag"
        ))
    };
    if image.is_empty() || image.len() > 255 {
        return Err(bad());
    }
    let (rest, digest) = match image.split_once('@') {
        Some((r, d)) => (r, Some(d)),
        None => (image, None),
    };
    if let Some(d) = digest {
        let hex = d.strip_prefix("sha256:").ok_or_else(bad)?;
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)) {
            return Err(bad());
        }
    }
    let name_start = rest.rfind('/').map_or(0, |i| i + 1);
    let (repo, tag) = match rest[name_start..].find(':') {
        Some(i) => (&rest[..name_start + i], Some(&rest[name_start + i + 1..])),
        None => (rest, None),
    };
    if let Some(t) = tag {
        let first_ok = t.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if !first_ok || t.len() > 128 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
            return Err(bad());
        }
    }
    let parts: Vec<&str> = repo.split('/').collect();
    let has_host = parts.len() > 1
        && (parts[0].contains('.') || parts[0].contains(':') || parts[0] == "localhost");
    let path = if has_host {
        let (host, port) = match parts[0].split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (parts[0], None),
        };
        let host_ok = !host.is_empty()
            && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            && host.starts_with(|c: char| c.is_ascii_alphanumeric());
        let port_ok = match port {
            None => true,
            Some(p) => !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()),
        };
        if !host_ok || !port_ok {
            return Err(bad());
        }
        &parts[1..]
    } else {
        &parts[..]
    };
    if path.is_empty() || !path.iter().all(|c| is_path_component(c)) {
        return Err(bad());
    }
    if !has_host && path.len() == 1 && path[0].starts_with(VPS_APP_PREFIX) {
        return Err(AgentError::Invalid(format!(
            "{image:?} is the panel's own tag for an app - use the image it was deployed from"
        )));
    }
    Ok(())
}

fn is_path_component(c: &str) -> bool {
    let b = c.as_bytes();
    let alnum = |x: u8| x.is_ascii_lowercase() || x.is_ascii_digit();
    if b.is_empty() || !alnum(b[0]) || !alnum(b[b.len() - 1]) {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        if alnum(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && !alnum(b[i]) {
            i += 1;
        }
        let sep = &c[start..i];
        if !(sep == "." || sep == "_" || sep == "__" || sep.bytes().all(|x| x == b'-')) {
            return false;
        }
    }
    true
}

fn format_cpus(cpus: f64) -> String {
    let s = format!("{cpus:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub fn render_unit(name: &str, port: u16, spec: &DockerSpec, docker: &str) -> String {
    let container = container_name(name);
    let mut run: Vec<String> = vec![
        format!("{docker} run --detach --name {container} --pull=never"),
        format!("--label vps-panel.app={name}"),
        format!("--env-file {APPS_ETC_DIR}/{name}.env"),
        format!("-p 127.0.0.1:{port}:{}", spec.container_port),
        "--add-host=host.docker.internal:host-gateway".into(),
        "--security-opt no-new-privileges".into(),
        format!("--pids-limit {PIDS_LIMIT}"),
    ];
    if spec.memory_mb > 0 {
        run.push(format!("--memory {}m", spec.memory_mb));
    }
    if spec.cpus > 0.0 {
        run.push(format!("--cpus {}", format_cpus(spec.cpus)));
    }
    run.push(format!("--log-opt {DOCKER_LOG_MAX_SIZE} --log-opt {DOCKER_LOG_MAX_FILE}"));
    for v in &spec.volumes {
        run.push(format!("-v {}:{v}", volume_name(name, v)));
    }
    run.push(current_tag(name));
    let docker_run = run.join(" \\\n  ");
    format!(
        "# Written by vps-panel-agent (docker_apps.rs) from {APPS_ETC_DIR}/{name}.docker.json.
# Change the app in the panel: a deploy, update or domain change rewrites it.
[Unit]
Description=VPS Panel app: {name} (Docker)
After=network-online.target docker.service
Wants=network-online.target
Requires=docker.service

[Service]
Type=simple
# The routing slot. The container keeps its own port; docker publishes it
# on 127.0.0.1 only and nginx routes the domain here.
Environment=PORT={port}
ExecStartPre=-{docker} rm -f {container}
ExecStartPre={docker_run}
# The main process follows the container's output into the journal and ends
# with it. Not `docker run` in the foreground: the unit would take the exit
# code an app gives SIGTERM (2, 143...) and every Stop would end \"failed\".
ExecStart={docker} logs --follow {container}
ExecStop=-{docker} stop -t 20 {container}
ExecStopPost=-{docker} rm -f {container}
# A container that exits for any reason is started again; Stop is not.
# Crash loops end after 5 starts in 5 minutes: StartLimit* come from
# /etc/systemd/system/vps-app-.service.d/10-vps-panel-start-limit.conf.
Restart=always
RestartSec=2s
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target
"
    )
}

fn docker_bin() -> AgentResult<&'static str> {
    DOCKER_CANDIDATES
        .iter()
        .copied()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| {
            AgentError::Invalid(
                "Docker is not installed - install it from the Docker card under Quick install first".into(),
            )
        })
}

pub fn unit_text(name: &str, port: u16, spec: &DockerSpec) -> AgentResult<String> {
    Ok(render_unit(name, port, spec, docker_bin()?))
}

pub async fn write_unit(name: &str, port: u16, spec: &DockerSpec) -> AgentResult<()> {
    let body = unit_text(name, port, spec)?;
    let path = PathBuf::from(format!("/etc/systemd/system/{}", unit_name(name)));
    fs_atomic::write(&path, body.as_bytes(), 0o644).await
}

async fn write_config(name: &str, spec: &DockerSpec) -> AgentResult<()> {
    let body = serde_json::to_string_pretty(spec)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("docker settings: {e}")))?;
    fs_atomic::ensure_dir(std::path::Path::new(APPS_ETC_DIR), 0o750).await?;
    fs_atomic::write(&config_path(name), format!("{body}\n").as_bytes(), 0o640).await
}

async fn image_id(reference: &str) -> Option<String> {
    exec::run("docker", ["image", "inspect", "--format", "{{.Id}}", reference])
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|id| id.starts_with("sha256:"))
}

async fn tag(source: &str, target: &str, task: &TaskHandle) -> AgentResult<()> {
    task.log(format!("$ docker tag {source} {target}"));
    exec::run("docker", ["tag", source, target]).await.map(|_| ())
}

async fn pull(image: &str, task: &TaskHandle) -> AgentResult<()> {
    task.log(format!("$ docker pull {image}"));
    let code = exec::run_streaming("docker", ["pull", image], |l| task.log(l.to_string())).await?;
    if code != 0 {
        return Err(AgentError::Invalid(format!(
            "docker pull {image} failed (exit {code}): check the image name and tag. \
             Private registries are not supported yet."
        )));
    }
    Ok(())
}

#[derive(Serialize, Debug, PartialEq)]
pub struct ImageInfo {
    pub id: String,
    pub exposed_ports: Vec<u16>,
    pub volumes: Vec<String>,
    pub user: String,
}

fn parse_image_info(json: &str) -> Option<ImageInfo> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let v = if let Some(first) = v.as_array().and_then(|a| a.first()) { first } else { &v };
    let config = v.get("Config");
    let keys = |field: &str| -> Vec<String> {
        config
            .and_then(|c| c.get(field))
            .and_then(|m| m.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    let mut exposed_ports: Vec<u16> = keys("ExposedPorts")
        .iter()
        .filter_map(|k| k.strip_suffix("/tcp").or(if k.contains('/') { None } else { Some(k.as_str()) }))
        .filter_map(|p| p.parse().ok())
        .collect();
    exposed_ports.sort_unstable();
    let mut volumes = keys("Volumes");
    volumes.sort();
    Some(ImageInfo {
        id: v.get("Id")?.as_str()?.to_string(),
        exposed_ports,
        volumes,
        user: config
            .and_then(|c| c.get("User"))
            .and_then(|u| u.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

async fn inspect_image(image: &str) -> Option<ImageInfo> {
    let out = exec::run("docker", ["image", "inspect", image]).await.ok()?;
    parse_image_info(&out.stdout)
}

async fn pull_and_describe(image: &str, task: &TaskHandle) -> AgentResult<()> {
    pull(image, task).await?;
    if let Some(info) = inspect_image(image).await {
        let ports: Vec<String> = info.exposed_ports.iter().map(|p| p.to_string()).collect();
        task.log(format!(
            "image {}: listens on {}; keeps {}",
            short_id(&info.id),
            if ports.is_empty() { "no declared port".to_string() } else { ports.join(", ") },
            if info.volumes.is_empty() { "no declared folders".to_string() } else { info.volumes.join(", ") },
        ));
    }
    Ok(())
}

fn short_id(id: &str) -> &str {
    let hex = id.strip_prefix("sha256:").unwrap_or(id);
    &hex[..hex.len().min(12)]
}

pub async fn verify_up(unit: &str, port: u16) -> Result<(), String> {
    apps::verify_unit_up(unit, port, Duration::from_secs(START_WAIT_SECS), Readiness::HttpAnswer).await
}

pub async fn run_deploy(
    cfg: &crate::config::Config,
    acme_email: &str,
    req: &CreateApp,
    task: &TaskHandle,
) -> AgentResult<()> {
    let spec = match &req.docker {
        Some(spec) => spec.clone(),
        None => read_config(&req.name).await.ok_or_else(|| {
            AgentError::Invalid(format!("{} has no saved Docker settings - give the image and port", req.name))
        })?,
    };
    validate_spec(&spec)?;
    docker_bin()?;
    let name = req.name.as_str();
    let src = source_dir(name);
    let repo_url = req.repo_url.as_deref();
    match (&spec.build, req.step.as_deref().unwrap_or("all")) {
        (_, "install") => Err(AgentError::Invalid("a Docker app has no install step".into())),
        (None, "pull") => pull_and_describe(&spec.image, task).await,
        (None, "build") => Err(AgentError::Invalid(
            "an image from a registry is not built here: Pull, then Deploy".into(),
        )),
        (None, "deploy") => Box::pin(deploy(cfg, acme_email, req, &spec, &spec.image, task)).await,
        (None, "all") => {
            pull_and_describe(&spec.image, task).await?;
            Box::pin(deploy(cfg, acme_email, req, &spec, &spec.image, task)).await
        }
        (Some(_), "pull") => Box::pin(apps::pull_source(cfg, name, &src, repo_url, true, task)).await,
        (Some(build), "build") => Box::pin(build_image(name, build, task)).await.map(|_| ()),
        (Some(_), "deploy") => Box::pin(deploy(cfg, acme_email, req, &spec, &build_tag(name), task)).await,
        (Some(build), "all") => {
            let before = app_git::head_commit(&src).await;
            Box::pin(apps::pull_source(cfg, name, &src, repo_url, false, task)).await?;
            if let Err(e) = Box::pin(build_image(name, build, task)).await {
                app_git::roll_back(&src, before.as_deref(), task).await;
                return Err(e);
            }
            let deployed = Box::pin(deploy(cfg, acme_email, req, &spec, &build_tag(name), task)).await;
            if deployed.is_err() && image_label(&current_tag(name), COMMIT_LABEL).await == before {
                app_git::roll_back(&src, before.as_deref(), task).await;
            }
            deployed
        }
        (_, other) => Err(AgentError::Invalid(format!(
            "unknown step '{other}' - expected pull / build / deploy / all"
        ))),
    }
}

async fn deploy(
    cfg: &crate::config::Config,
    acme_email: &str,
    req: &CreateApp,
    spec: &DockerSpec,
    source_ref: &str,
    task: &TaskHandle,
) -> AgentResult<()> {
    require_port(spec)?;
    let name = req.name.as_str();
    let unit = unit_name(name);
    let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit}"));
    let env_path = PathBuf::from(format!("{APPS_ETC_DIR}/{name}.env"));

    if apps::port_held_by_other(req.port, &unit).await {
        return Err(AgentError::Conflict(format!(
            "port {} is in use by something other than {unit}",
            req.port
        )));
    }
    if spec.build.is_none() && image_id(source_ref).await.is_none() {
        task.log(format!("{source_ref} is not on this server yet"));
        pull(source_ref, task).await?;
    }
    let new_id = image_id(source_ref).await.ok_or_else(|| {
        AgentError::Invalid(if spec.build.is_some() {
            "there is no build of this app yet: Build first".to_string()
        } else {
            format!("{source_ref} is not on this server after the pull")
        })
    })?;

    let first_deploy = !is_docker_app(name);
    let mut before = PreviousVersion::read(&unit, &unit_path, &env_path, &[&config_path(name)]).await;
    let images = (image_id(&current_tag(name)).await, image_id(&previous_tag(name)).await);
    let mut keep_unit = before.existed;
    let live: AgentResult<()> = async {
        prepare_folders_and_env(cfg, req, spec, first_deploy, &env_path, &mut before, task).await?;
        if images.0.as_ref().is_some_and(|cur| *cur != new_id) {
            tag(&current_tag(name), &previous_tag(name), task).await?;
        }
        tag(source_ref, &current_tag(name), task).await?;

        task.log(format!("writing systemd unit {}", unit_path.display()));
        write_unit(name, req.port, spec).await?;
        exec::run("systemctl", ["daemon-reload"]).await?;
        task.log(format!("systemctl enable + restart {unit}"));
        let _ = exec::run("systemctl", ["enable", &unit]).await;
        if let Err(e) = apps::app_systemctl(&["restart"], &unit).await {
            apps::log_journal_tail(&unit, 40, task).await;
            return Err(e);
        }
        keep_unit = true;
        task.log(format!(
            "waiting up to {START_WAIT_SECS}s for the app to answer on 127.0.0.1:{} (container port {}), then 10s to confirm it stays up",
            req.port, spec.container_port
        ));
        if let Err(reason) = verify_up(&unit, req.port).await {
            task.log(format!("=== {reason} ==="));
            apps::log_journal_tail(&unit, 80, task).await;
            return Err(AgentError::Conflict(format!("{reason}. See the container output above")));
        }
        keep_unit = before.existed;
        Box::pin(apps::publish_vhost(cfg, acme_email, req, task)).await
    }
    .await;
    if let Err(e) = live {
        if !before.goes_back(req.port) {
            return Err(before.stop_new_version(e, keep_unit).await);
        }
        task.log("the deploy failed: putting the previous version back");
        put_tag_back(&current_tag(name), images.0.as_deref(), task).await;
        put_tag_back(&previous_tag(name), images.1.as_deref(), task).await;
        let end = before.put_back(true, task).await;
        return Err(AgentError::Other(anyhow::anyhow!("{e}; {end}")));
    }
    apps::drop_stale_app_vhosts(name, &req.subdomain).await;
    Ok(())
}

async fn put_tag_back(reference: &str, image: Option<&str>, task: &TaskHandle) {
    match image {
        Some(id) => {
            if let Err(e) = tag(id, reference, task).await {
                task.log(format!("could not put {reference} back: {e}"));
            }
        }
        None => {
            let _ = exec::run("docker", ["rmi", reference]).await;
        }
    }
}

async fn prepare_folders_and_env(
    cfg: &crate::config::Config,
    req: &CreateApp,
    spec: &DockerSpec,
    first_deploy: bool,
    env_path: &std::path::Path,
    before: &mut PreviousVersion,
    task: &TaskHandle,
) -> AgentResult<()> {
    let name = req.name.as_str();
    task.log(format!("writing {}", config_path(name).display()));
    write_config(name, spec).await?;
    match apps::write_deploy_env(cfg, req.env.as_deref(), true, first_deploy, env_path, task).await {
        Ok(written) => before.wrote_env(written),
        Err(e) => {
            if first_deploy {
                let _ = fs_atomic::remove_if_exists(&config_path(name)).await;
            }
            return Err(e);
        }
    }
    for folder in &spec.volumes {
        let volume = volume_name(name, folder);
        match volume_owner(&volume).await {
            None => {
                task.log(format!("creating volume {volume} for {folder}"));
                exec::run("docker", ["volume", "create", "--label", &format!("vps-panel.app={name}"), &volume])
                    .await?;
            }
            Some(owner) if owner.is_empty() || owner == name => {}
            Some(owner) => {
                return Err(AgentError::Conflict(format!(
                    "the Docker volume {volume} for {folder} already holds the data of the app {owner} (the two names run together): keep that folder under another path, or give this app another name"
                )));
            }
        }
    }
    Ok(())
}

fn resolve_build_paths(src: &str, build: &BuildSpec) -> AgentResult<(PathBuf, PathBuf)> {
    let root = std::fs::canonicalize(src)
        .map_err(|_| AgentError::Invalid(format!("{src} does not exist yet: Pull first")))?;
    let inside = |p: &std::path::Path| p.starts_with(&root);
    let context = std::fs::canonicalize(root.join(&build.context))
        .ok()
        .filter(|c| inside(c) && c.is_dir())
        .ok_or_else(|| {
            AgentError::Invalid(format!("build folder {:?} is not a folder in the repository", build.context))
        })?;
    let dockerfile = std::fs::canonicalize(context.join(&build.dockerfile))
        .ok()
        .filter(|d| inside(d) && d.is_file())
        .ok_or_else(|| {
            AgentError::Invalid(format!(
                "no Dockerfile at {:?} in build folder {:?}",
                build.dockerfile, build.context
            ))
        })?;
    Ok((context, dockerfile))
}

pub(crate) async fn built_commit(name: &str) -> Option<String> {
    image_label(&current_tag(name), COMMIT_LABEL).await
}

async fn image_label(reference: &str, label: &str) -> Option<String> {
    let format = format!("{{{{index .Config.Labels \"{label}\"}}}}");
    exec::run("docker", ["image", "inspect", "--format", &format, reference])
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|v| !v.is_empty() && v != "<no value>")
}

async fn ensure_buildkit(task: &TaskHandle) -> bool {
    if exec::run("docker", ["buildx", "version"]).await.is_ok() {
        return true;
    }
    task.log("Docker's BuildKit builder (docker-buildx) is missing - installing it");
    let installed = exec::run_streaming_envs(
        "apt-get",
        ["install", "-y", "docker-buildx"],
        [("DEBIAN_FRONTEND", "noninteractive")],
        |l| task.log(l.to_string()),
    )
    .await;
    if matches!(installed, Ok(0)) && exec::run("docker", ["buildx", "version"]).await.is_ok() {
        return true;
    }
    task.log("could not install docker-buildx: using Docker's legacy builder (no RUN --mount)");
    false
}

async fn build_image(name: &str, build: &BuildSpec, task: &TaskHandle) -> AgentResult<String> {
    let src = source_dir(name);
    let (context, dockerfile) = resolve_build_paths(&src, build)?;
    let commit = app_git::head_commit(&src).await;
    let buildkit = ensure_buildkit(task).await;
    let mut args: Vec<String> = vec!["build".into()];
    if buildkit {
        args.push("--progress=plain".into());
    }
    args.extend(["--pull".into(), "-t".into(), build_tag(name)]);
    args.extend(["--label".into(), format!("vps-panel.app={name}")]);
    if let Some(c) = &commit {
        args.extend(["--label".into(), format!("{COMMIT_LABEL}={c}")]);
    }
    args.extend(["-f".into(), dockerfile.display().to_string()]);
    for kv in &build.args {
        args.extend(["--build-arg".into(), format!("{}={}", kv.key, kv.value)]);
    }
    args.push(context.display().to_string());
    task.log(format!(
        "$ docker build -t {} -f {} {}{}",
        build_tag(name),
        dockerfile.display(),
        context.display(),
        if build.args.is_empty() { "" } else { " (+ build variables)" }
    ));
    let envs: Vec<(&str, &str)> = if buildkit { Vec::new() } else { vec![("DOCKER_BUILDKIT", "0")] };
    let run = exec::run_streaming_envs("docker", args.iter(), envs, |l| task.log(l.to_string()));
    let code = match tokio::time::timeout(Duration::from_secs(BUILD_TIMEOUT_SECS), run).await {
        Err(_) => {
            return Err(AgentError::Invalid(format!(
                "the build ran longer than {} minutes and was stopped",
                BUILD_TIMEOUT_SECS / 60
            )))
        }
        Ok(r) => r?,
    };
    if code != 0 {
        return Err(AgentError::Invalid(format!(
            "docker build failed (exit {code}): see the build output above"
        )));
    }
    let id = image_id(&build_tag(name))
        .await
        .ok_or_else(|| AgentError::Invalid("the build finished but left no image".into()))?;
    task.log(format!(
        "built {} from commit {}",
        short_id(&id),
        commit.as_deref().map(app_git::short_commit).unwrap_or("(unknown)")
    ));
    Ok(id)
}

pub async fn run_update(
    cfg: &crate::config::Config,
    name: &str,
    after: &AfterUpdate,
    repo_url: Option<&str>,
    task: &TaskHandle,
) -> AgentResult<()> {
    let spec = read_config(name).await.ok_or(AgentError::NotFound)?;
    docker_bin()?;
    let Some(build) = &spec.build else {
        if spec.image.contains('@') {
            task.log("the image is pinned to a digest, so there is nothing newer to pull");
            return start_if_down(after, task).await;
        }
        if let Err(e) = pull(&spec.image, task).await {
            return Err(AgentError::Other(anyhow::anyhow!("{e}. The app keeps running the current image.")));
        }
        return Box::pin(swap_in(name, &spec.image, &spec.image, after, task)).await;
    };
    let src = source_dir(name);
    apps::normalize_checkout_owner(cfg, &src).await;
    let before = app_git::head_commit(&src).await;
    Box::pin(apps::pull_checkout(cfg, name, &src, repo_url, task)).await?;
    let head = app_git::head_commit(&src).await;
    if head.is_some() && head == image_label(&current_tag(name), COMMIT_LABEL).await {
        task.log(format!(
            "already running commit {}",
            head.as_deref().map(app_git::short_commit).unwrap_or_default()
        ));
        return start_if_down(after, task).await;
    }
    if let Err(e) = Box::pin(build_image(name, build, task)).await {
        let checkout = app_git::roll_back(&src, before.as_deref(), task).await;
        return Err(AgentError::Other(anyhow::anyhow!(
            "{e}. The app keeps running the current build{}",
            checkout.sentence()
        )));
    }
    let what = format!("commit {}", head.as_deref().map(app_git::short_commit).unwrap_or("(unknown)"));
    if let Err(e) = Box::pin(swap_in(name, &build_tag(name), &what, after, task)).await {
        let checkout = app_git::roll_back(&src, before.as_deref(), task).await;
        return Err(AgentError::Other(anyhow::anyhow!("{e}{}", checkout.sentence())));
    }
    Ok(())
}

async fn start_if_down(after: &AfterUpdate, task: &TaskHandle) -> AgentResult<()> {
    let unit = after.unit();
    if apps::unit_prop(&unit, "ActiveState").await == "active" {
        return Ok(());
    }
    let Some(port) = after.port_to_start(task).await else {
        return Ok(());
    };
    task.log(format!("{unit} is not running: starting it"));
    let up = match apps::app_systemctl(&["restart"], &unit).await {
        Ok(()) => verify_up(&unit, port).await,
        Err(e) => Err(format!("{unit} could not be started: {e}")),
    };
    let Err(reason) = up else {
        task.log("the app is up");
        return Ok(());
    };
    apps::log_journal_tail(&unit, 60, task).await;
    if !after.ran_before() {
        after.stop_again().await;
    }
    Err(AgentError::Other(anyhow::anyhow!("there is nothing newer, and the app does not start: {reason}")))
}

async fn swap_in(
    name: &str,
    source_ref: &str,
    what: &str,
    after: &AfterUpdate,
    task: &TaskHandle,
) -> AgentResult<()> {
    let unit = unit_name(name);
    let new_id = image_id(source_ref)
        .await
        .ok_or_else(|| AgentError::Invalid(format!("{source_ref} is not on this server")))?;
    let cur_id = image_id(&current_tag(name)).await;
    if cur_id.as_deref() == Some(new_id.as_str()) {
        task.log(format!("already on the newest {what} ({})", short_id(&new_id)));
        return start_if_down(after, task).await;
    }
    let old_previous = image_id(&previous_tag(name)).await;
    if cur_id.is_some() {
        tag(&current_tag(name), &previous_tag(name), task).await?;
    }
    tag(source_ref, &current_tag(name), task).await?;

    let Some(port) = after.port_to_start(task).await else {
        return Ok(());
    };
    task.log(format!("restarting {unit} on {what} ({})", short_id(&new_id)));
    let up = match apps::app_systemctl(&["restart"], &unit).await {
        Ok(()) => verify_up(&unit, port).await,
        Err(e) => Err(format!("{unit} could not be restarted: {e}")),
    };
    match up {
        Ok(()) => {
            if let Some(old) = old_previous {
                if Some(&old) != cur_id.as_ref() && old != new_id {
                    let _ = exec::run("docker", ["rmi", &old]).await;
                }
            }
            task.log("the new image is up");
            Ok(())
        }
        Err(reason) => {
            task.log(format!("=== {reason} ==="));
            apps::log_journal_tail(&unit, 60, task).await;
            if cur_id.is_none() {
                if !after.ran_before() {
                    after.stop_again().await;
                }
                return Err(AgentError::Other(anyhow::anyhow!(
                    "{reason}; there was no previous image to roll back to"
                )));
            }
            task.log("rolling back to the previous image");
            tag(&previous_tag(name), &current_tag(name), task).await?;
            let rollback = if !after.ran_before() {
                after.stop_again().await.to_string()
            } else if !after.still_wanted().await {
                "the app was stopped meanwhile, so the previous image is back but not started".to_string()
            } else {
                let _ = apps::app_systemctl(&["restart"], &unit).await;
                match verify_up(&unit, port).await {
                    Ok(()) => "the previous image is running again".to_string(),
                    Err(e) => format!("the previous image did not come back up either: {e}"),
                }
            };
            Err(AgentError::Other(anyhow::anyhow!(
                "the new image did not stay up ({reason}); {rollback}"
            )))
        }
    }
}

pub async fn remove_app(name: &str, spec: &DockerSpec, wipe: bool) {
    let _ = exec::run("docker", ["rm", "-f", &container_name(name)]).await;
    for t in [current_tag(name), previous_tag(name), build_tag(name)] {
        let _ = exec::run("docker", ["rmi", &t]).await;
    }
    let _ = fs_atomic::remove_if_exists(&config_path(name)).await;
    if !wipe {
        return;
    }
    let mut volumes: Vec<String> = spec.volumes.iter().map(|v| volume_name(name, v)).collect();
    if let Ok(out) = exec::run(
        "docker",
        ["volume", "ls", "-q", "--filter", &format!("label=vps-panel.app={name}")],
    )
    .await
    {
        for v in out.stdout.lines().map(str::trim).filter(|v| !v.is_empty()) {
            if !volumes.iter().any(|x| x == v) {
                volumes.push(v.to_string());
            }
        }
    }
    for v in volumes {
        if volume_owner(&v).await.as_deref() != Some(name) {
            continue;
        }
        let _ = exec::run("docker", ["volume", "rm", &v]).await;
    }
}

#[derive(Serialize)]
pub struct VolumeInfo {
    pub container_path: String,
    pub volume: String,
    pub host_path: Option<String>,
}

#[derive(Serialize)]
pub struct DockerAppInfo {
    pub spec: DockerSpec,
    pub current_id: Option<String>,
    pub previous_id: Option<String>,
    pub current_commit: Option<String>,
    pub previous_commit: Option<String>,
    pub volumes: Vec<VolumeInfo>,
}

pub async fn info(Path(name): Path<String>) -> AgentResult<Json<DockerAppInfo>> {
    validate_name(&name)?;
    let spec = read_config(&name).await.ok_or(AgentError::NotFound)?;
    let mut volumes = Vec::new();
    for folder in &spec.volumes {
        let volume = volume_name(&name, folder);
        let host_path = exec::run("docker", ["volume", "inspect", "--format", "{{.Mountpoint}}", &volume])
            .await
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|p| !p.is_empty());
        volumes.push(VolumeInfo {
            container_path: folder.clone(),
            volume,
            host_path,
        });
    }
    Ok(Json(DockerAppInfo {
        current_id: image_id(&current_tag(&name)).await,
        previous_id: image_id(&previous_tag(&name)).await,
        current_commit: image_label(&current_tag(&name), COMMIT_LABEL).await,
        previous_commit: image_label(&previous_tag(&name), COMMIT_LABEL).await,
        spec,
        volumes,
    }))
}

#[derive(Serialize)]
pub struct ImageStatus {
    pub image: String,
    pub current_id: Option<String>,
    pub update_available: Option<bool>,
    pub error: Option<String>,
}

pub async fn image_status(Path(name): Path<String>) -> AgentResult<Json<ImageStatus>> {
    validate_name(&name)?;
    let spec = read_config(&name).await.ok_or(AgentError::NotFound)?;
    let current_id = image_id(&current_tag(&name)).await;
    let mut status = ImageStatus {
        image: spec.image.clone(),
        current_id: current_id.clone(),
        update_available: None,
        error: None,
    };
    if spec.build.is_some() {
        status.error = Some("built from Git: its updates are new commits (the git status)".into());
        return Ok(Json(status));
    }
    if spec.image.contains('@') {
        status.update_available = Some(false);
        return Ok(Json(status));
    }
    let Some(current) = current_id else {
        status.error = Some("the app's image is not on this server - Deploy it again".into());
        return Ok(Json(status));
    };
    match tokio::time::timeout(
        Duration::from_secs(REGISTRY_TIMEOUT_SECS),
        crate::handlers::quick_install::remote_image_config_digests(&spec.image),
    )
    .await
    {
        Err(_) => status.error = Some(format!("the registry did not answer within {REGISTRY_TIMEOUT_SECS}s")),
        Ok(remote) if remote.is_empty() => {
            status.error = Some(format!("could not read {} from its registry", spec.image))
        }
        Ok(remote) => status.update_available = Some(!remote.contains(&current)),
    }
    Ok(Json(status))
}

#[derive(Serialize)]
pub struct DockerStatus {
    pub installed: bool,
    pub running: bool,
    pub version: Option<String>,
}

pub async fn status() -> Json<DockerStatus> {
    let installed = docker_bin().is_ok();
    let version = if installed {
        exec::run("docker", ["version", "--format", "{{.Server.Version}}"])
            .await
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    Json(DockerStatus {
        installed,
        running: version.is_some(),
        version,
    })
}

#[derive(Deserialize)]
pub struct ImageQuery {
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
}

pub async fn image_info(Query(q): Query<ImageQuery>) -> AgentResult<Json<ImageInfo>> {
    let reference = match (q.image.as_deref().map(str::trim), q.app.as_deref()) {
        (Some(image), _) if !image.is_empty() => {
            validate_image(image)?;
            image.to_string()
        }
        (_, Some(app)) => {
            validate_name(app)?;
            build_tag(app)
        }
        _ => return Err(AgentError::Invalid("give image or app".into())),
    };
    inspect_image(&reference).await.map(Json).ok_or(AgentError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> DockerSpec {
        DockerSpec {
            image: "louislam/uptime-kuma:1".into(),
            container_port: 3001,
            volumes: vec!["/app/data".into()],
            memory_mb: 512,
            cpus: 1.0,
            build: None,
        }
    }

    fn built() -> DockerSpec {
        DockerSpec {
            image: String::new(),
            build: Some(BuildSpec {
                context: ".".into(),
                dockerfile: "Dockerfile".into(),
                args: vec![],
            }),
            ..spec()
        }
    }

    #[test]
    fn image_names_docker_accepts() {
        for ok in [
            "nginx",
            "nginx:1.27-alpine",
            "louislam/uptime-kuma:1",
            "ghcr.io/owner/app:v1.4.0",
            "registry.example.com:5000/team/app",
            "localhost/app:dev",
            "my_org/my__app",
            "a/b-c--d",
            "n8nio/n8n@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "ghcr.io/owner/app:1@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(validate_image(ok).is_ok(), "{ok} should be valid");
        }
    }

    #[test]
    fn image_names_that_are_refused() {
        for bad in [
            "",
            "-v",
            "--privileged",
            "Nginx",
            "nginx:",
            "nginx:-x",
            "nginx latest",
            "nginx;rm",
            "a//b",
            "a/.b",
            "a/b_",
            "a/b___c",
            "nginx@sha256:abc",
            "nginx:%n",
            "nginx:$HOME",
            "-registry.io/app",
            "vps-app-other:current",
        ] {
            assert!(validate_image(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn folders_to_keep() {
        assert!(validate_volume_path("/app/data").is_ok());
        assert!(validate_volume_path("/var/lib/postgresql/data").is_ok());
        for bad in ["app/data", "/", "/a/../b", "/a//b", "/a/./b", "/a b", "/a:b", "/a,b", "/__"] {
            assert!(validate_volume_path(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn volume_names() {
        assert_eq!(volume_name("kuma", "/app/data"), "vps-app-kuma-app-data");
        assert_eq!(volume_name("pg", "/var/lib/postgresql/data"), "vps-app-pg-var-lib-postgresql-data");
        assert_eq!(volume_name("x", "/Data_2"), "vps-app-x-data-2");
    }

    #[test]
    fn normalize_and_collisions() {
        let s = normalize_spec(DockerSpec {
            image: " nginx:1 ".into(),
            volumes: vec!["/data/".into(), " ".into(), "/data".into(), "/cache".into()],
            ..spec()
        });
        assert_eq!(s.image, "nginx:1");
        assert_eq!(s.volumes, vec!["/data".to_string(), "/cache".to_string()]);
        let clash = DockerSpec { volumes: vec!["/app/data".into(), "/app-data".into()], ..spec() };
        assert!(validate_spec(&clash).is_err());
    }

    #[test]
    fn limits() {
        assert!(validate_spec(&spec()).is_ok());
        assert!(validate_spec(&DockerSpec { memory_mb: 0, cpus: 0.0, ..spec() }).is_ok());
        assert!(validate_spec(&DockerSpec { memory_mb: 32, ..spec() }).is_err());
        assert!(validate_spec(&DockerSpec { cpus: 0.05, ..spec() }).is_err());
        assert!(validate_spec(&DockerSpec { cpus: f64::NAN, ..spec() }).is_err());
        assert!(validate_spec(&DockerSpec { cpus: 100_000.0, ..spec() }).is_err());
        assert!(validate_spec(&DockerSpec { container_port: 0, ..spec() }).is_ok());
        assert!(require_port(&DockerSpec { container_port: 0, ..spec() }).is_err());
        assert!(require_port(&spec()).is_ok());
        assert_eq!(format_cpus(1.0), "1");
        assert_eq!(format_cpus(0.5), "0.5");
        assert_eq!(format_cpus(1.25), "1.25");
    }

    #[test]
    fn saved_settings_get_the_default_limits() {
        let s: DockerSpec = serde_json::from_str(r#"{"image":"nginx","container_port":80}"#).unwrap();
        assert_eq!((s.memory_mb, s.cpus, s.volumes.len()), (1024, 1.0, 0));
    }

    #[test]
    fn unit_publishes_on_loopback_only() {
        let unit = render_unit("kuma", 7010, &spec(), "/usr/bin/docker");
        assert!(unit.contains("-p 127.0.0.1:7010:3001"));
        assert!(!unit.contains("0.0.0.0"));
        assert!(unit.contains("Environment=PORT=7010"));
        assert!(unit.contains("--env-file /etc/vps-panel/apps/kuma.env"));
        assert!(unit.contains("-v vps-app-kuma-app-data:/app/data"));
        assert!(unit.contains("--memory 512m"));
        assert!(unit.contains("--cpus 1"));
        assert!(unit.contains("--security-opt no-new-privileges"));
        assert!(unit.contains("--pull=never"));
        assert!(unit.contains("Requires=docker.service"));
        assert!(!unit.contains("--privileged") && !unit.contains("--network"));
        assert!(unit.contains("ExecStart=/usr/bin/docker logs --follow vps-app-kuma\n"));
        assert!(unit.contains("Restart=always"));
        let run: Vec<&str> = unit
            .lines()
            .skip_while(|l| !l.starts_with("ExecStartPre=/usr/bin/docker run --detach"))
            .take_while(|l| !l.starts_with('#') && !l.starts_with("ExecStart="))
            .collect();
        assert!(run.len() > 5);
        assert_eq!(run[run.len() - 1], "  vps-app-kuma:current");
        assert!(run[..run.len() - 1].iter().all(|l| l.ends_with(" \\")));
    }

    #[test]
    fn unit_without_limits_or_folders() {
        let s = DockerSpec { memory_mb: 0, cpus: 0.0, volumes: vec![], ..spec() };
        let unit = render_unit("web", 7011, &s, "/usr/bin/docker");
        assert!(!unit.contains("--memory") && !unit.contains("--cpus") && !unit.contains(" -v "));
    }

    #[test]
    fn build_settings() {
        assert!(validate_spec(&built()).is_ok());
        assert!(validate_spec(&DockerSpec { image: "nginx".into(), ..built() }).is_err());
        let tidy = normalize_spec(DockerSpec {
            build: Some(BuildSpec {
                context: " ./apps/web/ ".into(),
                dockerfile: "".into(),
                args: vec![
                    EnvKv { key: " NODE_ENV ".into(), value: "production".into() },
                    EnvKv { key: " ".into(), value: "x".into() },
                ],
            }),
            ..built()
        });
        let b = tidy.build.as_ref().unwrap();
        assert_eq!((b.context.as_str(), b.dockerfile.as_str(), b.args.len()), ("apps/web", "Dockerfile", 1));
        assert_eq!(b.args[0].key, "NODE_ENV");
        assert!(validate_spec(&tidy).is_ok());
        let with = |context: &str, dockerfile: &str| DockerSpec {
            build: Some(BuildSpec { context: context.into(), dockerfile: dockerfile.into(), args: vec![] }),
            ..built()
        };
        assert!(validate_spec(&with("apps/web", "docker/Dockerfile.prod")).is_ok());
        for (c, d) in [("../x", "Dockerfile"), ("/etc", "Dockerfile"), ("-x", "Dockerfile"), ("a//b", "Dockerfile"), (".", "../Dockerfile"), (".", "-f"), (".", "a b")] {
            assert!(validate_spec(&with(c, d)).is_err(), "{c:?} {d:?} should be refused");
        }
        let bad_arg = DockerSpec {
            build: Some(BuildSpec { args: vec![EnvKv { key: "A-B".into(), value: "1".into() }], ..built().build.unwrap() }),
            ..built()
        };
        assert!(validate_spec(&bad_arg).is_err());
        let old: DockerSpec = serde_json::from_str(r#"{"image":"nginx","container_port":80}"#).unwrap();
        assert!(old.build.is_none());
        let saved: DockerSpec =
            serde_json::from_str(r#"{"container_port":3000,"build":{"context":"web"}}"#).unwrap();
        assert_eq!(saved.image, "");
        assert_eq!(saved.build.unwrap().dockerfile, "Dockerfile");
    }

    #[cfg(unix)]
    #[test]
    fn build_paths_stay_in_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join("Dockerfile"), "FROM scratch
").unwrap();
        std::fs::write(root.join("web/Dockerfile"), "FROM scratch
").unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), root.join("Evil")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        let src = root.to_str().unwrap();
        let b = |context: &str, dockerfile: &str| BuildSpec {
            context: context.into(),
            dockerfile: dockerfile.into(),
            args: vec![],
        };
        let (ctx, df) = resolve_build_paths(src, &b(".", "Dockerfile")).unwrap();
        assert_eq!((ctx.clone(), df), (std::fs::canonicalize(&root).unwrap(), std::fs::canonicalize(root.join("Dockerfile")).unwrap()));
        assert!(resolve_build_paths(src, &b("web", "Dockerfile")).is_ok());
        assert!(resolve_build_paths(src, &b(".", "web/Dockerfile")).is_ok());
        assert!(resolve_build_paths(src, &b(".", "Evil")).is_err());
        assert!(resolve_build_paths(src, &b("up", "secret")).is_err());
        assert!(resolve_build_paths(src, &b(".", "missing")).is_err());
        assert!(resolve_build_paths(src, &b("web", "web")).is_err());
        assert!(resolve_build_paths(dir.path().join("nope").to_str().unwrap(), &b(".", "Dockerfile")).is_err());
    }

    #[test]
    fn image_info_from_inspect() {
        let json = r#"[{"Id":"sha256:abc","Config":{"User":"node","ExposedPorts":{"3001/tcp":{},"53/udp":{},"80/tcp":{}},"Volumes":{"/app/data":{}}}}]"#;
        assert_eq!(
            parse_image_info(json),
            Some(ImageInfo {
                id: "sha256:abc".into(),
                exposed_ports: vec![80, 3001],
                volumes: vec!["/app/data".into()],
                user: "node".into(),
            })
        );
        let bare = r#"[{"Id":"sha256:def","Config":{"ExposedPorts":null,"Volumes":null}}]"#;
        let info = parse_image_info(bare).unwrap();
        assert!(info.exposed_ports.is_empty() && info.volumes.is_empty() && info.user.is_empty());
    }
}
