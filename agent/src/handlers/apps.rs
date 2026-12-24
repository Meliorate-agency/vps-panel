use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::app_git;
use crate::handlers::docker_apps;
use crate::handlers::nginx as nginx_handler;
use crate::ipc::{OkResponse, TaskAccepted};
use crate::nginx_template::AppVhostTemplate;
use crate::state::AppState;
use crate::systemd_template::AppServiceTemplate;
use crate::validate::{clean_exec_start, is_safe_subdomain, is_unit_path, validate_name};
use askama::Template;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::time::{sleep, Duration};

mod after_update;
mod folder;
mod names;
mod previous;

pub(crate) use after_update::AfterUpdate;
pub(crate) use folder::{home_for, owner_of_new_app_folder, protect_apps_root, read_plain_file};
pub(crate) use previous::PreviousVersion;

use folder::PinnedDir;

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

#[derive(Deserialize)]
pub struct CreateApp {
    pub name: String,
    pub source_dir: String,
    pub port: u16,
    pub subdomain: String,
    #[serde(default)]
    pub exec_start: Option<String>,
    #[serde(default)]
    pub env: Option<Vec<EnvKv>>,
    pub issue_ssl: bool,
    #[serde(default)]
    pub skip_dns_check: bool,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub docker: Option<docker_apps::DockerSpec>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct EnvKv {
    pub key: String,
    pub value: String,
}

#[derive(Serialize)]
pub struct AppRow {
    pub name: String,
    pub subdomain: String,
    pub port: u16,
    pub source_dir: String,
    pub active: String,
    pub sub: String,
    pub kind: String,
    pub source_dir_state: String,
    pub runtime: String,
    pub image: Option<String>,
    pub docker_build: bool,
}

const APPS_BASE_DIR: &str = "/srv/apps";

fn looks_like_app_name(s: &str) -> bool {
    if s.is_empty() || s.starts_with('.') {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Deserialize)]
pub struct PatchEnv {
    pub env: Vec<EnvKv>,
}

#[derive(Serialize)]
pub struct EnvFileEntry {
    pub path: String,
    pub abs_path: String,
    pub size: u64,
    pub content: String,
    pub too_large: bool,
}

#[derive(Serialize)]
pub struct EnvFilesResp {
    pub source_dir: String,
    pub files: Vec<EnvFileEntry>,
    pub truncated: bool,
}

#[derive(Deserialize)]
pub struct SaveEnvFile {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub restart: bool,
}

#[derive(Serialize)]
pub struct SaveEnvFileResp {
    pub ok: bool,
    pub restarted: Option<String>,
}

#[derive(Deserialize)]
pub struct DeleteEnvFile {
    pub path: String,
    #[serde(default)]
    pub restart: bool,
}

#[derive(Deserialize)]
pub struct SetEntrypoint {
    pub exec_start: String,
}

#[derive(Serialize)]
pub struct SetEntrypointResp {
    pub ok: bool,
    pub restarted: bool,
}

pub(crate) const VPS_APP_PREFIX: &str = "vps-app-";

const ENV_SCAN_IGNORE_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".next",
    ".turbo",
    ".cache",
    ".svelte-kit",
    ".nuxt",
    ".vercel",
    ".output",
    "dist",
    "build",
    "out",
    "coverage",
    "vendor",
    "target",
];
const ENV_SCAN_MAX_DEPTH: usize = 4;
const ENV_SCAN_MAX_RESULTS: usize = 50;
const ENV_FILE_MAX_INLINE: u64 = 256 * 1024;
const ENV_FILE_MAX_WRITE: usize = 1024 * 1024;

pub async fn list(State(state): State<AppState>) -> AgentResult<Json<Vec<AppRow>>> {
    let out = exec::run(
        "systemctl",
        ["list-units", "--type=service", "--all", "--no-pager", "--no-legend", "--plain", "vps-app-*.service"],
    )
    .await?;
    let mut rows = Vec::new();
    let mut seen_source_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut units: Vec<(String, String, String)> = Vec::new();
    for line in out.stdout.lines() {
        let mut parts = line.split_whitespace();
        let unit = parts.next().unwrap_or("");
        let _load = parts.next();
        let active = parts.next().unwrap_or("").to_string();
        let sub = parts.next().unwrap_or("").to_string();
        let Some(name) = app_name_of_unit(unit) else {
            continue;
        };
        units.push((name.to_string(), active, sub));
    }
    for name in app_units_on_disk().await {
        if units.iter().any(|(n, _, _)| *n == name) {
            continue;
        }
        let unit = format!("{VPS_APP_PREFIX}{name}.service");
        let shown = exec::run("systemctl", ["show", &unit, "--no-pager"])
            .await
            .map(|o| o.stdout)
            .unwrap_or_default();
        units.push((
            name,
            field(&shown, "ActiveState=").unwrap_or_else(|| "inactive".to_string()),
            field(&shown, "SubState=").unwrap_or_else(|| "dead".to_string()),
        ));
    }
    for (name, active, sub) in units {
        let (subdomain, port, source_dir) = lookup_app(&state, &name).await.unwrap_or_default();
        if !source_dir.is_empty() {
            seen_source_dirs.insert(source_dir.clone());
        }
        let docker = docker_apps::read_config(&name).await;
        let (runtime, image, docker_build) = docker_fields(docker.as_ref());
        let source_dir_state = source_dir_state_for(&source_dir, image.is_some()).await;
        rows.push(AppRow {
            name,
            subdomain,
            port,
            source_dir,
            active,
            sub,
            kind: "panel".into(),
            source_dir_state,
            runtime,
            image,
            docker_build,
        });
    }

    if let Ok(mut entries) = tokio::fs::read_dir(APPS_BASE_DIR).await {
        let panel_names: std::collections::HashSet<String> =
            rows.iter().map(|r| r.name.clone()).collect();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let Ok(ft) = entry.file_type().await else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
                continue;
            };
            if !looks_like_app_name(&name) {
                continue;
            }
            let source_dir = format!("{APPS_BASE_DIR}/{name}");
            if panel_names.contains(&name) || seen_source_dirs.contains(&source_dir) {
                continue;
            }
            let (active, sub) = external_service_status(&name).await;
            let source_dir_state = classify_dir(&source_dir).await;
            rows.push(AppRow {
                name,
                subdomain: String::new(),
                port: 0,
                source_dir,
                active,
                sub,
                kind: "external".into(),
                source_dir_state,
                runtime: runtime_label(false),
                image: None,
                docker_build: false,
            });
        }
    }

    rows.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(rows))
}

fn app_name_of_unit(unit: &str) -> Option<&str> {
    let name = unit.strip_prefix(VPS_APP_PREFIX)?.strip_suffix(".service")?;
    validate_name(name).is_ok().then_some(name)
}

async fn app_units_on_disk() -> Vec<String> {
    let mut names = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir("/etc/systemd/system").await else {
        return names;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().and_then(app_name_of_unit) else {
            continue;
        };
        if entry.path().is_file() {
            names.push(name.to_string());
        }
    }
    names
}

fn runtime_label(docker: bool) -> String {
    if docker { "docker" } else { "node" }.to_string()
}

fn docker_fields(docker: Option<&docker_apps::DockerSpec>) -> (String, Option<String>, bool) {
    match docker {
        None => (runtime_label(false), None, false),
        Some(d) if d.build.is_some() => (runtime_label(true), None, true),
        Some(d) => (runtime_label(true), Some(d.image.clone()), false),
    }
}

async fn source_dir_state_for(source_dir: &str, image_app: bool) -> String {
    if image_app {
        "none".to_string()
    } else if source_dir.is_empty() {
        "missing".to_string()
    } else {
        classify_dir(source_dir).await
    }
}

async fn external_service_status(name: &str) -> (String, String) {
    let unit = format!("{name}.service");
    let out = match exec::run("systemctl", ["show", &unit, "--no-pager"]).await {
        Ok(o) => o,
        Err(_) => return (String::new(), String::new()),
    };
    let active = field(&out.stdout, "ActiveState=").unwrap_or_default();
    let sub = field(&out.stdout, "SubState=").unwrap_or_default();
    if field(&out.stdout, "LoadState=").as_deref() == Some("not-found") {
        return (String::new(), String::new());
    }
    (active, sub)
}

#[derive(Serialize)]
pub struct GitStatus {
    pub has_repo: bool,
    pub behind: u32,
    pub ahead: u32,
    pub current_sha: Option<String>,
    pub upstream_sha: Option<String>,
    pub error: Option<String>,
}

const PAGE_CHECK_LIMIT: Duration = Duration::from_secs(15);

pub async fn git_status(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<GitStatus>> {
    check_git(&state, &name, PAGE_CHECK_LIMIT, false).await.map(Json)
}

pub(crate) async fn check_git(
    state: &AppState,
    name: &str,
    limit: Duration,
    wait_for_first_copy: bool,
) -> AgentResult<GitStatus> {
    validate_name(name)?;
    let managed = lookup_app(state, name).await;
    let is_managed = managed.is_some();
    let dir = match managed {
        Some((_, _, dir)) if !dir.is_empty() => dir,
        _ => format!("{APPS_BASE_DIR}/{name}"),
    };
    let mut status = GitStatus {
        has_repo: false,
        behind: 0,
        ahead: 0,
        current_sha: None,
        upstream_sha: None,
        error: None,
    };
    if !std::path::Path::new(&dir).join(".git").is_dir() {
        return Ok(status);
    }
    status.has_repo = true;
    PinnedDir::open(std::path::Path::new(&dir))?;
    if is_managed {
        normalize_checkout_owner(&state.config, &dir).await;
    }
    let owner = app_git::owner_of(std::path::Path::new(&dir))?;
    let owner = owner.as_ref();
    status.error = if is_managed {
        fetch_for_check(state, name, owner, &dir, limit, wait_for_first_copy).await
    } else {
        Some("the panel does not manage this app, so it does not check for updates".to_string())
    };

    let short = |out: exec::ExecOutput| out.stdout.trim().to_string();
    let running = running_commit(name, owner, &dir).await;
    let running = running.as_deref().unwrap_or("HEAD");
    status.current_sha = app_git::owner_git(owner, Some(&dir), None, &["rev-parse", "--short", running])
        .await
        .ok()
        .map(short);
    status.upstream_sha = app_git::owner_git(owner, Some(&dir), None, &["rev-parse", "--short", "@{u}"])
        .await
        .ok()
        .map(short);
    if status.upstream_sha.is_none() {
        if status.error.is_none() {
            status.error = Some(match app_git::followed_branch(owner, &dir).await {
                Some(branch) => format!(
                    "the repository no longer has the branch {branch} that this app follows - \
                     bring that branch back in the repository, or delete the app together with its folder \
                     (save any files it keeps there first) and deploy it again"
                ),
                None => "no upstream tracking branch (HEAD doesn't track a remote)".to_string(),
            });
        }
        return Ok(status);
    }

    let range = format!("{running}...@{{u}}");
    if let Ok(o) =
        app_git::owner_git(owner, Some(&dir), None, &["rev-list", "--left-right", "--count", &range]).await
    {
        let mut parts = o.stdout.split_whitespace().map(|s| s.parse::<u32>().unwrap_or(0));
        status.ahead = parts.next().unwrap_or(0);
        status.behind = parts.next().unwrap_or(0);
    }
    Ok(status)
}

async fn fetch_for_check(
    state: &AppState,
    name: &str,
    owner: Option<&app_git::Owner>,
    dir: &str,
    limit: Duration,
    wait_for_first_copy: bool,
) -> Option<String> {
    let Some(url) = fetch_url(state, name, owner, dir).await else {
        return Some("no Repository URL: set it on the app page so the panel can check for updates".to_string());
    };
    if let Err(e) = check_repo_url(&url) {
        return Some(e.to_string());
    }
    let gid = owner.map(|o| o.gid);
    let mirror = match app_git::update_mirror_within(name, &url, gid, limit, wait_for_first_copy).await {
        Ok(mirror) => mirror,
        Err(AgentError::Conflict(still_copying)) => return Some(still_copying),
        Err(e) => return Some(format!("git fetch failed: {e}")),
    };
    let synced = async {
        app_git::point_origin_at_mirror(owner, dir, &mirror).await?;
        app_git::owner_git(owner, Some(dir), Some(&mirror), &["fetch", "--quiet", "--prune", "origin"]).await
    }
    .await;
    synced.err().map(|e| format!("git fetch failed: {e}"))
}

async fn running_commit(name: &str, owner: Option<&app_git::Owner>, dir: &str) -> Option<String> {
    let commit = if docker_apps::is_docker_app(name) {
        docker_apps::built_commit(name).await?
    } else {
        held_running_commit(&running_commit_file(name)).await?
    };
    (app_git::is_commit(&commit) && app_git::has_commit(owner, dir, &commit).await).then_some(commit)
}

pub async fn get(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<AppRow>> {
    validate_name(&name)?;

    let panel_data = lookup_app(&state, &name).await;
    if let Some((subdomain, port, source_dir)) = panel_data {
        let unit = format!("{VPS_APP_PREFIX}{name}.service");
        let out = exec::run("systemctl", ["show", &unit, "--no-pager"]).await?;
        let active = field(&out.stdout, "ActiveState=").unwrap_or_default();
        let sub = field(&out.stdout, "SubState=").unwrap_or_default();
        let docker = docker_apps::read_config(&name).await;
        let (runtime, image, docker_build) = docker_fields(docker.as_ref());
        let source_dir_state = source_dir_state_for(&source_dir, image.is_some()).await;
        return Ok(Json(AppRow {
            name,
            subdomain,
            port,
            source_dir,
            active,
            sub,
            kind: "panel".into(),
            source_dir_state,
            runtime,
            image,
            docker_build,
        }));
    }

    let source_dir = format!("{APPS_BASE_DIR}/{name}");
    let meta = tokio::fs::metadata(&source_dir).await.ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        let (active, sub) = external_service_status(&name).await;
        let source_dir_state = classify_dir(&source_dir).await;
        return Ok(Json(AppRow {
            name,
            subdomain: String::new(),
            port: 0,
            source_dir,
            active,
            sub,
            kind: "external".into(),
            source_dir_state,
            runtime: runtime_label(false),
            image: None,
            docker_build: false,
        }));
    }

    Err(AgentError::NotFound)
}

pub async fn create(
    State(state): State<AppState>,
    Json(req): Json<CreateApp>,
) -> AgentResult<Json<TaskAccepted>> {
    validate_name(&req.name)?;
    if !is_safe_subdomain(&req.subdomain) {
        return Err(AgentError::Invalid("invalid subdomain".into()));
    }
    check_port(req.port)?;
    validate_source_dir(&req.source_dir)?;
    if !is_unit_path(&req.source_dir) {
        return Err(AgentError::Invalid(
            "source_dir must not contain spaces, quotes, backslashes or %".into(),
        ));
    }
    if let Some(env) = &req.env {
        validate_env_keys(env)?;
    }
    let mut req = req;
    req.exec_start = req.exec_start.as_deref().map(clean_exec_start).transpose()?;
    if resolve_runtime(&req).await? == "docker" {
        req.runtime = Some("docker".into());
        match req.docker.take() {
            Some(spec) => {
                let spec = docker_apps::normalize_spec(spec);
                docker_apps::validate_spec(&spec)?;
                if matches!(req.step.as_deref().unwrap_or("all"), "deploy" | "all") {
                    docker_apps::require_port(&spec)?;
                }
                req.docker = Some(spec);
            }
            None if docker_apps::is_docker_app(&req.name) => {}
            None => {
                return Err(AgentError::Invalid(
                    "a new Docker app needs its image and container port".into(),
                ))
            }
        }
    }
    names::refuse_taken_name(&state.config.panel_host, &req.name, &req.subdomain).await?;
    refuse_if_app_task_running(&state, &req.name)?;

    let task = state.tasks.create(&format!("apps.create:{}", req.name));
    let task_id = task.id.clone();
    let cfg = state.config.clone();
    let panel_db = state.panel_db.clone();

    tokio::spawn(async move {
        task.start();
        let acme_email = crate::handlers::ssl::resolve_acme_email(&panel_db, &cfg);
        let result = run_deploy(&cfg, &acme_email, &req, &task).await;
        match result {
            Ok(()) => {
                task.log("done");
                task.finish(true);
            }
            Err(e) => {
                task.log(format!("error: {e}"));
                task.finish(false);
            }
        }
    });

    Ok(Json(TaskAccepted { task_id }))
}

fn check_port(port: u16) -> AgentResult<()> {
    if port < 1024 {
        return Err(AgentError::Invalid("port must be between 1024 and 65535".into()));
    }
    if port == crate::handlers::sites::PANEL_PORT {
        return Err(AgentError::Invalid(format!(
            "port {port} is this panel itself; use the port the app listens on"
        )));
    }
    Ok(())
}

fn validate_source_dir(dir: &str) -> AgentResult<()> {
    if dir.is_empty() {
        return Ok(());
    }
    if !dir.starts_with('/') || dir.chars().any(|c| c.is_control()) || dir.split('/').any(|seg| seg == "..") {
        return Err(AgentError::Invalid(
            "source_dir must be an absolute path with no control characters or .. segments".into(),
        ));
    }
    Ok(())
}

async fn resolve_runtime(req: &CreateApp) -> AgentResult<&'static str> {
    let is_docker = docker_apps::is_docker_app(&req.name);
    let has_unit = PathBuf::from(format!("/etc/systemd/system/{VPS_APP_PREFIX}{}.service", req.name)).exists();
    let wanted = match req.runtime.as_deref() {
        None if is_docker => "docker",
        None | Some("node") => "node",
        Some("docker") => "docker",
        Some(other) => {
            return Err(AgentError::Invalid(format!(
                "unknown runtime {other:?} - expected node or docker"
            )))
        }
    };
    if wanted == "node" && is_docker {
        return Err(AgentError::Conflict(format!(
            "{} is a Docker app - delete it first to deploy a Node app under that name",
            req.name
        )));
    }
    if wanted == "docker" && has_unit && !is_docker {
        return Err(AgentError::Conflict(format!(
            "{} is a Node app - delete it first to deploy a Docker app under that name",
            req.name
        )));
    }
    Ok(wanted)
}

async fn run_deploy(
    cfg: &crate::config::Config,
    acme_email: &str,
    req: &CreateApp,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    if req.runtime.as_deref() == Some("docker") {
        return Box::pin(docker_apps::run_deploy(cfg, acme_email, req, task)).await;
    }
    let unit_name = format!("{VPS_APP_PREFIX}{}.service", req.name);
    let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit_name}"));
    let env_path = PathBuf::from(format!("/etc/vps-panel/apps/{}.env", req.name));

    let step = req.step.as_deref().unwrap_or("all");
    let do_pull = matches!(step, "pull" | "all");
    let do_install = matches!(step, "install" | "all");
    let do_build = matches!(step, "build" | "all");
    let do_deploy = matches!(step, "deploy" | "all");
    if !do_pull && !do_install && !do_build && !do_deploy {
        return Err(AgentError::Invalid(format!(
            "unknown step '{step}' — expected pull / install / build / deploy / all"
        )));
    }
    if do_deploy && port_held_by_other(req.port, &unit_name).await {
        return Err(AgentError::Conflict(format!(
            "port {} is in use by something other than {unit_name}",
            req.port
        )));
    }

    let start_command = if do_deploy {
        let kept = match &req.exec_start {
            Some(given) => given.clone(),
            None => existing_exec_start(&unit_path)
                .await
                .unwrap_or_else(|| "/usr/bin/npm start".to_string()),
        };
        clean_exec_start(&kept)?
    } else {
        String::new()
    };
    protect_apps_root().await;
    if PathBuf::from(&req.source_dir).exists() {
        PinnedDir::open(std::path::Path::new(&req.source_dir))?;
    }

    let mut snapshot = if (do_install || do_build) && PathBuf::from(&req.source_dir).is_dir() {
        Some(ArtifactSnapshot::take(&req.name, &req.source_dir, task).await)
    } else {
        None
    };
    if do_pull {
        if let Some(snapshot) = &mut snapshot {
            normalize_checkout_owner(cfg, &req.source_dir).await;
            snapshot.hold_commit(app_git::head_commit(&req.source_dir).await).await;
        }
        let pulled = pull_source(cfg, &req.name, &req.source_dir, req.repo_url.as_deref(), step == "pull", task).await;
        if let (Err(_), Some(snapshot)) = (&pulled, &snapshot) {
            snapshot.discard().await;
        }
        pulled?;
    }
    if let Some(snapshot) = &snapshot {
        if !(do_install && has_lockfile(&req.source_dir).await) {
            snapshot.separate_modules(task).await;
        }
    }
    let staged: AgentResult<()> = async {
        if (do_install || do_build) && !PathBuf::from(&req.source_dir).is_dir() {
            return Err(AgentError::Invalid(format!(
                "source_dir does not exist: {} - run Pull first",
                req.source_dir
            )));
        }
        if do_install {
            install_packages(cfg, &req.source_dir, task).await?;
        }
        if do_build {
            let build_env: Vec<(String, String)> = match &req.env {
                Some(env) => env.iter().map(|kv| (kv.key.clone(), kv.value.clone())).collect(),
                None => build_env_for(&req.name).await,
            };
            run_build(cfg, &req.source_dir, &build_env, task).await?;
        }
        if do_deploy {
            check_ready_to_start(req, &unit_name, task).await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = staged {
        if let Some(snapshot) = &snapshot {
            snapshot.restore(task).await;
        }
        return Err(e);
    }
    if !do_deploy {
        if let Some(snapshot) = &snapshot {
            snapshot.discard().await;
        }
        return Ok(());
    }

    let mut before = PreviousVersion::read(&unit_name, &unit_path, &env_path, &[]).await;
    let mut keep_unit = before.existed;
    let live: AgentResult<()> = async {
        before.wrote_env(write_deploy_env(cfg, req.env.as_deref(), false, true, &env_path, task).await?);
        task.log(format!("writing systemd unit {}", unit_path.display()));
        let unit_body = AppServiceTemplate {
            name: &req.name,
            working_dir: &req.source_dir,
            exec_start: &start_command,
            user: "apps",
            env_file: env_path.to_str().unwrap(),
            port: req.port,
        }
        .render()
        .map_err(|e| AgentError::Other(anyhow::anyhow!("askama: {e}")))?;
        fs_atomic::write(&unit_path, unit_body.as_bytes(), 0o644).await?;

        task.log("systemctl daemon-reload");
        exec::run("systemctl", ["daemon-reload"]).await?;
        task.log(format!("systemctl enable + restart {unit_name}"));
        let _ = exec::run("systemctl", ["enable", &unit_name]).await;
        if let Some(snapshot) = &snapshot {
            snapshot.mark_restarted().await;
        }
        app_systemctl(&["restart"], &unit_name).await?;
        keep_unit = true;

        task.log(format!(
            "waiting up to {}s for the app to bind 127.0.0.1:{}, then {APP_STABLE_SECS}s to confirm it stays up",
            BIND_WAIT.as_secs(),
            req.port
        ));
        if let Err(reason) = verify_app_up(&unit_name, req.port, BIND_WAIT).await {
            task.log(format!("=== {reason} ==="));
            log_journal_tail(&unit_name, 80, task).await;
            return Err(AgentError::Conflict(format!("{reason}. See the journal lines above for why")));
        }
        keep_unit = before.existed;
        publish_vhost(cfg, acme_email, req, task).await
    }
    .await;
    if let Err(e) = live {
        return Err(before.undo_deploy(e, req.port, keep_unit, snapshot.as_ref(), task).await);
    }
    if let Some(snapshot) = &snapshot {
        snapshot.discard().await;
    }
    forget_running_commit(&req.name).await;
    drop_stale_app_vhosts(&req.name, &req.subdomain).await;
    Ok(())
}

async fn check_ready_to_start(
    req: &CreateApp,
    unit_name: &str,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    task.log(format!("validating source dir {}", req.source_dir));
    if !PathBuf::from(&req.source_dir).is_dir() {
        return Err(AgentError::Invalid(format!(
            "source_dir does not exist: {}",
            req.source_dir
        )));
    }
    if port_held_by_other(req.port, unit_name).await {
        return Err(AgentError::Conflict(format!(
            "port {} is in use by something other than {unit_name}",
            req.port
        )));
    }
    if !req.skip_dns_check {
        task.log(format!("checking DNS for {}", req.subdomain));
        if let Err(e) = dns_resolves_locally(&req.subdomain).await {
            task.log(format!("dns check warning: {e} (continuing)"));
        }
    }
    Ok(())
}

pub(crate) async fn drop_stale_app_vhosts(name: &str, keep: &str) {
    let Ok(mut entries) = tokio::fs::read_dir("/etc/nginx/sites-available").await else {
        return;
    };
    let marker = format!("# vps-app:{name}");
    let mut stale = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file = entry.file_name().to_string_lossy().into_owned();
        if file == keep {
            continue;
        }
        if let Ok(body) = tokio::fs::read_to_string(entry.path()).await {
            if body.lines().next().map(str::trim) == Some(marker.as_str()) {
                stale.push(file);
            }
        }
    }
    for subdomain in stale {
        remove_app_vhost(name, &subdomain).await;
    }
}

pub(crate) async fn write_deploy_env(
    cfg: &crate::config::Config,
    env: Option<&[EnvKv]>,
    docker: bool,
    kept_is_for_systemd: bool,
    env_path: &std::path::Path,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<Option<Vec<u8>>> {
    let _guard = crate::handlers::agent_env::env_lock().await;
    let mut written = None;
    match env {
        Some(env) => {
            task.log(format!("writing env file {}", env_path.display()));
            fs_atomic::ensure_dir(env_path.parent().unwrap(), 0o750).await?;
            let body = render_app_env(env, docker);
            fs_atomic::write(env_path, body.as_bytes(), 0o640).await?;
            written = Some(body.into_bytes());
        }
        None if env_path.exists() && docker && kept_is_for_systemd => {
            let body = tokio::fs::read_to_string(env_path).await.map_err(AgentError::Io)?;
            let for_docker = unit_env_to_docker(&body);
            if for_docker == body {
                task.log(format!("keeping the existing env file {}", env_path.display()));
            } else {
                task.log(format!(
                    "keeping the variables in {}, written the way docker reads them",
                    env_path.display()
                ));
                fs_atomic::write(env_path, for_docker.as_bytes(), 0o640).await?;
                written = Some(for_docker.into_bytes());
            }
        }
        None if env_path.exists() => {
            task.log(format!("keeping the existing env file {}", env_path.display()));
        }
        None => {
            task.log(format!("writing an empty env file {}", env_path.display()));
            fs_atomic::ensure_dir(env_path.parent().unwrap(), 0o750).await?;
            fs_atomic::write(env_path, b"", 0o640).await?;
            written = Some(Vec::new());
        }
    }
    if cfg.apps_uid != 0 {
        let _ = fs_atomic::chown_blocking(env_path, 0, cfg.apps_gid);
    }
    Ok(written)
}

pub(crate) async fn publish_vhost(
    cfg: &crate::config::Config,
    acme_email: &str,
    req: &CreateApp,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    names::refuse_taken_name(&cfg.panel_host, &req.name, &req.subdomain).await?;
    let vhost_path = PathBuf::from(format!("/etc/nginx/sites-available/{}", req.subdomain));
    let site_vhost = PathBuf::from(format!("/etc/nginx/sites-available/site-{}", req.subdomain));
    if site_vhost.exists() {
        task.log(format!(
            "skipping app vhost - site already serves {} ({})",
            req.subdomain,
            site_vhost.display()
        ));
        return Ok(());
    }
    let cert_path = format!("/etc/vps-panel/certs/{}/fullchain.pem", req.subdomain);
    let key_path = format!("/etc/vps-panel/certs/{}/privkey.pem", req.subdomain);
    let cert_exists = std::path::Path::new(&cert_path).exists();
    let vhost_body = |ssl_enabled: bool| {
        AppVhostTemplate {
            name: &req.name,
            server_name: &req.subdomain,
            upstream_port: req.port,
            ssl_enabled,
            cert_path: &cert_path,
            key_path: &key_path,
            acme_webroot: crate::nginx_template::ACME_WEBROOT,
        }
        .render()
        .map_err(|e| AgentError::Other(anyhow::anyhow!("askama: {e}")))
    };

    task.log(format!("writing nginx vhost {}", vhost_path.display()));
    if let Err(e) = put_vhost(&req.subdomain, &vhost_body(cert_exists)?).await {
        task.log("nginx did not take the new configuration, so it was removed again");
        return Err(e);
    }

    if req.issue_ssl && !cert_exists {
        task.log("issuing SSL via instant-acme");
        if let Err(e) = crate::handlers::ssl::issue_for(cfg, acme_email, &req.subdomain, task).await {
            task.log(format!("ssl issuance failed: {e} (vhost remains on HTTP)"));
        } else {
            task.log("rewriting vhost with SSL enabled");
            if let Err(e) = put_vhost(&req.subdomain, &vhost_body(true)?).await {
                task.log(format!("nginx did not take the HTTPS configuration: {e} (vhost remains on HTTP)"));
            }
        }
    }

    Ok(())
}

async fn put_vhost(subdomain: &str, body: &str) -> AgentResult<()> {
    let vhost = PathBuf::from(format!("/etc/nginx/sites-available/{subdomain}"));
    let link = PathBuf::from(format!("/etc/nginx/sites-enabled/{subdomain}"));
    let previous = tokio::fs::read(&vhost).await.ok();
    let link_existed = tokio::fs::symlink_metadata(&link).await.is_ok();
    let taken = async {
        fs_atomic::write(&vhost, body.as_bytes(), 0o644).await?;
        if !link_existed {
            symlink(&vhost, &link).map_err(AgentError::Io)?;
        }
        nginx_handler::test_config().await?;
        exec::run("systemctl", ["reload", "nginx"]).await.map(|_| ())
    }
    .await;
    if taken.is_err() {
        if !link_existed {
            let _ = fs_atomic::remove_if_exists(&link).await;
        }
        let _ = match &previous {
            Some(body) => fs_atomic::write(&vhost, body, 0o644).await,
            None => fs_atomic::remove_if_exists(&vhost).await,
        };
        if nginx_handler::test_config().await.is_ok() {
            let _ = exec::run("systemctl", ["reload", "nginx"]).await;
        }
    }
    taken
}

pub(crate) async fn pull_source(
    cfg: &crate::config::Config,
    name: &str,
    source_dir: &str,
    repo_url: Option<&str>,
    required: bool,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    if let Some(repo_url) = repo_url {
        let repo_url = repo_url.trim();
        check_repo_url(repo_url)?;
        let src = PathBuf::from(source_dir);
        let is_existing_clone = src.join(".git").is_dir();
        let owner = if is_existing_clone {
            normalize_checkout_owner(cfg, source_dir).await;
            app_git::owner_of(&src)?
        } else {
            app_git::owner_for_uid(cfg.apps_uid)?
        };
        let mirror = app_git::update_mirror(name, repo_url, owner.as_ref().map(|o| o.gid), Some(task))
            .await?;
        if is_existing_clone {
            app_git::point_origin_at_mirror(owner.as_ref(), source_dir, &mirror).await?;
            drop_own_lockfile(source_dir, task).await;
            task.log(format!(
                "pulling latest from {} into {}",
                app_git::shown_url(repo_url),
                src.display()
            ));
            app_git::owner_git_logged(
                owner.as_ref(),
                Some(source_dir),
                Some(&mirror),
                &["pull", "--ff-only"],
                task,
            )
            .await?;
        } else {
            if src.exists() {
                let mut rd = tokio::fs::read_dir(&src).await.map_err(AgentError::Io)?;
                if rd.next_entry().await.map_err(AgentError::Io)?.is_some() {
                    return Err(AgentError::Conflict(format!(
                        "source_dir {} is non-empty and not a git checkout - refusing to clone over it",
                        src.display()
                    )));
                }
            } else {
                fs_atomic::ensure_dir(&src, 0o755).await?;
            }
            if cfg.apps_uid != 0 {
                fs_atomic::chown_blocking(&src, cfg.apps_uid, cfg.apps_gid)?;
            }
            app_git::trust_mirror(owner.as_ref(), &mirror).await?;
            task.log(format!("cloning {} into {}", app_git::shown_url(repo_url), src.display()));
            app_git::owner_git_logged(
                owner.as_ref(),
                None,
                Some(&mirror),
                &["clone", "--no-hardlinks", &mirror, source_dir],
                task,
            )
            .await?;
        }
        give_to_apps(cfg, source_dir).await?;
    } else if required {
        return Err(AgentError::Invalid(
            "pull step requires a repo_url".into(),
        ));
    } else {
        task.log("no repo_url - skipping git pull step");
    }

    Ok(())
}

fn check_repo_url(repo_url: &str) -> AgentResult<()> {
    if !is_safe_git_url(repo_url) {
        return Err(AgentError::Invalid(format!(
            "refusing repo URL {:?} - must be https://… or git@…:…",
            app_git::shown_url(repo_url)
        )));
    }
    if let Some(misuse_hint) = misused_alias_hint(repo_url) {
        return Err(AgentError::Invalid(misuse_hint));
    }
    Ok(())
}

fn misused_alias_hint(repo_url: &str) -> Option<String> {
    if repo_url.contains("://") {
        return None;
    }
    let providers = ["github.com", "gitlab.com", "bitbucket.org"];
    let at_pos = repo_url.find('@')?;
    let after_at = &repo_url[at_pos + 1..];
    let colon_pos = after_at.find(':')?;
    let host_part = &after_at[..colon_pos];
    if !providers.iter().any(|p| host_part.eq_ignore_ascii_case(p)) {
        return None;
    }
    let user_part = &repo_url[..at_pos];
    if user_part == "git" {
        return None;
    }
    let path_part = &after_at[colon_pos + 1..];
    Some(format!(
        "git URL '{repo_url}' uses '{user_part}@' as the SSH user, but {host_part} requires the user to be 'git'. \
        If '{user_part}' is a Host alias from /root/.ssh/config, the correct form is 'git@{user_part}:{path_part}' \
        (alias in the *host* position, not the user)."
    ))
}

fn is_safe_git_url(url: &str) -> bool {
    if url.is_empty() || url.len() > 1024 || url.starts_with('-') {
        return false;
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '|' | '&' | '$' | '`' | '\\'))
    {
        return false;
    }
    if let Some(rest) = ["https://", "http://", "ssh://"].iter().find_map(|p| url.strip_prefix(p)) {
        return !rest.is_empty() && !rest.starts_with('-');
    }
    let Some((user_host, path)) = url.split_once(':') else {
        return false;
    };
    let Some((user, host)) = user_host.split_once('@') else {
        return false;
    };
    let word = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    word(user) && word(host) && !path.is_empty() && !path.starts_with('-') && !path.starts_with(':')
}

const NPM_STEP_LIMIT: Duration = Duration::from_secs(docker_apps::BUILD_TIMEOUT_SECS);
const STEP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

async fn run_npm(
    cfg: &crate::config::Config,
    source_dir: &str,
    args: &[&str],
    app_env: &[(String, String)],
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    let what = format!("npm {}", npm_step_name(args));
    let argv: Vec<String> = std::iter::once("npm").chain(args.iter().copied()).map(str::to_string).collect();
    let app_env = app_env.iter().filter(|(key, _)| is_valid_env_key(key)).cloned();
    let log = |line: &str| task.log(line.to_string());
    let ended = if cfg.apps_uid == 0 {
        let script = ["-c", r#"umask 022; exec "$@""#, "sh"].map(str::to_string);
        exec::run_streaming_limited("sh", script.iter().chain(&argv), app_env, NPM_STEP_LIMIT, log).await?
    } else {
        let mut envs = step_env(cfg.apps_uid);
        envs.extend(app_env);
        let dir = std::path::Path::new(source_dir);
        exec::run_streaming_as_user(&argv, &envs, dir, (cfg.apps_uid, cfg.apps_gid), NPM_STEP_LIMIT, log).await?
    };
    match ended {
        exec::Ended::Exited(0) => Ok(()),
        exec::Ended::Exited(code) => Err(AgentError::Subprocess {
            cmd: "npm".to_string(),
            code,
            stderr: format!("{what} exited with code {code} (see task log above)"),
        }),
        exec::Ended::TimedOut => {
            let minutes = NPM_STEP_LIMIT.as_secs() / 60;
            task.log(format!(
                "=== {what} was still running after {minutes} minutes and was stopped ==="
            ));
            Err(AgentError::Other(anyhow::anyhow!(
                "{what} ran longer than {minutes} minutes and was stopped. A script that keeps \
                 running (a dev server, a build in watch mode) never finishes: it has to exit when it is done"
            )))
        }
    }
}

fn step_env(uid: u32) -> Vec<(String, String)> {
    let user = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)).ok().flatten();
    let (name, home) = user.map_or(("apps".to_string(), APPS_BASE_DIR.to_string()), |u| {
        (u.name, u.dir.display().to_string())
    });
    [
        ("PATH", STEP_PATH.to_string()),
        ("LANG", "C.UTF-8".to_string()),
        ("TERM", "dumb".to_string()),
        ("HOME", home_for(&home)),
        ("USER", name.clone()),
        ("LOGNAME", name),
    ]
    .map(|(key, value)| (key.to_string(), value))
    .to_vec()
}

fn npm_step_name(args: &[&str]) -> String {
    let mut words = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if *arg == "--prefix" {
            args.next();
        } else if !arg.starts_with('-') {
            words.push(*arg);
        }
    }
    words.join(" ")
}

pub(crate) async fn rollback_unit(unit_path: &std::path::Path) {
    let _ = fs_atomic::remove_if_exists(unit_path).await;
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
}

const APP_UNIT_DROPIN_DIR: &str = "/etc/systemd/system/vps-app-.service.d";
const APP_UNIT_DROPIN: &str = "/etc/systemd/system/vps-app-.service.d/10-vps-panel-start-limit.conf";
const APP_UNIT_DROPIN_BODY: &str = "\
# Written by vps-panel-agent (apps.rs::ensure_app_unit_defaults). systemd applies
# a `vps-app-.service.d` drop-in to every vps-app-*.service.
#
# The unit restarts on failure after 2s, too slowly for systemd's default start
# limit (5 starts in 10s) to ever trip, so an app that crashed on boot restarted
# forever. After 5 starts in 5 minutes the unit now stays failed. Panel actions
# run `systemctl reset-failed` first, so Start/Restart/Update always go through.
[Unit]
StartLimitIntervalSec=300
StartLimitBurst=5
";

pub async fn ensure_app_unit_defaults() {
    protect_apps_root().await;
    app_git::take_logins_out_of_mirrors().await;
    let current = tokio::fs::read_to_string(APP_UNIT_DROPIN).await.ok();
    if current.as_deref() == Some(APP_UNIT_DROPIN_BODY) {
        return;
    }
    let dir = std::path::Path::new(APP_UNIT_DROPIN_DIR);
    if let Err(e) = fs_atomic::ensure_dir(dir, 0o755).await {
        tracing::warn!(error = %e, "could not create {APP_UNIT_DROPIN_DIR}");
        return;
    }
    let path = std::path::Path::new(APP_UNIT_DROPIN);
    if let Err(e) = fs_atomic::write(path, APP_UNIT_DROPIN_BODY.as_bytes(), 0o644).await {
        tracing::warn!(error = %e, "could not write {APP_UNIT_DROPIN}");
        return;
    }
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    tracing::info!("installed app unit start limit drop-in");
}

pub(crate) async fn app_systemctl(args: &[&str], unit: &str) -> AgentResult<()> {
    let _ = exec::run("systemctl", ["reset-failed", unit]).await;
    let mut full: Vec<&str> = args.to_vec();
    full.push(unit);
    exec::run("systemctl", full).await.map(|_| ())
}

pub(crate) async fn unit_prop(unit: &str, prop: &str) -> String {
    exec::run("systemctl", ["show", "-p", prop, "--value", unit])
        .await
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default()
}

async fn unit_restarts(unit: &str) -> u64 {
    unit_prop(unit, "NRestarts").await.parse().unwrap_or(0)
}

const APP_STABLE_SECS: u64 = 10;
const BIND_WAIT: Duration = Duration::from_secs(45);

pub(crate) async fn meant_to_run(unit: &str) -> bool {
    unit_prop(unit, "UnitFileState").await.starts_with("enabled") || is_up(unit).await
}

async fn is_up(unit: &str) -> bool {
    matches!(unit_prop(unit, "ActiveState").await.as_str(), "active" | "activating" | "reloading")
}

async fn verify_app_up(unit: &str, port: u16, bind_wait: Duration) -> Result<(), String> {
    verify_unit_up(unit, port, bind_wait, Readiness::Listening).await
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Readiness {
    Listening,
    HttpAnswer,
}

pub(crate) async fn verify_unit_up(
    unit: &str,
    port: u16,
    bind_wait: Duration,
    readiness: Readiness,
) -> Result<(), String> {
    use tokio::net::TcpStream;
    let baseline = unit_restarts(unit).await;
    let deadline = tokio::time::Instant::now() + bind_wait;
    loop {
        if unit_restarts(unit).await > baseline {
            return Err(format!("{unit} crashed while starting and systemd restarted it"));
        }
        let state = unit_prop(unit, "ActiveState").await;
        if state == "failed" || state == "inactive" {
            return Err(format!("{unit} exited while starting (state: {state})"));
        }
        let ready = match readiness {
            Readiness::Listening => TcpStream::connect(("127.0.0.1", port)).await.is_ok(),
            Readiness::HttpAnswer => http_answers(port).await,
        };
        if ready {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(match readiness {
                Readiness::Listening => format!("{unit} did not bind port {port} within {}s", bind_wait.as_secs()),
                Readiness::HttpAnswer => format!(
                    "{unit} did not answer HTTP on 127.0.0.1:{port} within {}s (is the container port right?)",
                    bind_wait.as_secs()
                ),
            });
        }
        sleep(Duration::from_millis(500)).await;
    }
    for _ in 0..APP_STABLE_SECS {
        sleep(Duration::from_secs(1)).await;
        if unit_restarts(unit).await > baseline || unit_prop(unit, "ActiveState").await != "active" {
            return Err(format!(
                "{unit} bound port {port} but crashed within {APP_STABLE_SECS}s"
            ));
        }
    }
    Ok(())
}

async fn http_answers(port: u16) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let probe = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\nUser-Agent: vps-panel-agent\r\n\r\n")
            .await
            .ok()?;
        let mut byte = [0u8; 1];
        (stream.read(&mut byte).await.ok()? > 0).then_some(())
    };
    matches!(tokio::time::timeout(Duration::from_secs(3), probe).await, Ok(Some(())))
}

pub(crate) async fn log_journal_tail(unit: &str, lines: u32, task: &crate::ipc::tasks::TaskHandle) {
    let n = lines.to_string();
    match exec::run(
        "journalctl",
        ["-u", unit, "-n", n.as_str(), "--no-pager", "--output=short-iso"],
    )
    .await
    {
        Ok(out) => {
            task.log(format!("--- last {lines} journal lines of {unit} ---"));
            for line in out.stdout.lines() {
                task.log(line.to_string());
            }
        }
        Err(_) => task.log(format!("(could not read the journal; run journalctl -u {unit})")),
    }
}

const RUNTIME_ARTIFACT_DIRS: &[&str] = &["node_modules", ".next", ".output", "dist", "build", "out"];

const BUILD_SNAPSHOT_BASE: &str = "/var/lib/vps-panel/build-snapshots";

const SNAPSHOT_COMPLETE: &str = ".complete";
const SNAPSHOT_COMMIT: &str = ".commit";
const SNAPSHOT_RESTARTED: &str = ".restarted";
const RUNNING_COMMITS: &str = ".running";
const LINKED_ARTIFACT: &str = "node_modules";
const DISK_HEADROOM: u64 = 512 * 1024 * 1024;

pub(crate) struct ArtifactSnapshot {
    source_dir: PathBuf,
    live: Option<PinnedDir>,
    dir: PathBuf,
    names: Vec<&'static str>,
    commit: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Restored {
    build: bool,
    checkout: app_git::Rollback,
}

impl Restored {
    fn complete(&self) -> bool {
        self.build && self.checkout != app_git::Rollback::Stuck
    }
}

const LOCKFILE: &str = "package-lock.json";

async fn has_lockfile(source_dir: &str) -> bool {
    std::path::Path::new(source_dir).join(LOCKFILE).is_file()
        && app_git::tracks_file(source_dir, LOCKFILE).await != Some(false)
}

async fn drop_own_lockfile(source_dir: &str, task: &crate::ipc::tasks::TaskHandle) {
    if !std::path::Path::new(source_dir).join(LOCKFILE).is_file()
        || app_git::tracks_file(source_dir, LOCKFILE).await != Some(false)
    {
        return;
    }
    let Ok(dir) = PinnedDir::open(std::path::Path::new(source_dir)) else {
        return;
    };
    if tokio::fs::remove_file(dir.join(LOCKFILE)).await.is_ok() {
        task.log(format!("removed a {LOCKFILE} that an earlier install made and the repository does not have"));
    }
}

fn running_commit_file(name: &str) -> PathBuf {
    PathBuf::from(format!("{BUILD_SNAPSHOT_BASE}/{RUNNING_COMMITS}/{name}"))
}

async fn held_running_commit(file: &std::path::Path) -> Option<String> {
    let commit = tokio::fs::read_to_string(file).await.ok()?;
    let commit = commit.trim();
    app_git::is_commit(commit).then(|| commit.to_string())
}

async fn forget_running_commit(name: &str) {
    let _ = fs_atomic::remove_if_exists(&running_commit_file(name)).await;
}

async fn artifact_parts(dir: &std::path::Path) -> AgentResult<Option<(PinnedDir, Vec<PathBuf>)>> {
    if !dir.ends_with(".next") {
        return Ok(None);
    }
    let mut parts = Vec::new();
    let pinned = PinnedDir::open(dir)?;
    let mut entries = tokio::fs::read_dir(pinned.join(".")).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.file_name() != "cache" {
            parts.push(entry.path());
        }
    }
    Ok(Some((pinned, parts)))
}

async fn fits_on_disk(paths: &[PathBuf], target: &std::path::Path) -> bool {
    let mut args = vec![std::ffi::OsString::from("-skc"), "--".into()];
    args.extend(paths.iter().map(|p| p.clone().into_os_string()));
    let Ok(out) = exec::run("du", &args).await else {
        return true;
    };
    let kib = out
        .stdout
        .lines()
        .last()
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0);
    crate::handlers::files::available_bytes(target).is_none_or(|free| free >= kib * 1024 + DISK_HEADROOM)
}

async fn copy_artifact(live: &std::path::Path, saved: &std::path::Path) -> AgentResult<bool> {
    let parts = artifact_parts(live).await?;
    let sources = parts.as_ref().map_or_else(|| vec![live.to_path_buf()], |(_, parts)| parts.clone());
    let room = saved.parent().unwrap_or(saved);
    if !sources.is_empty() && !fits_on_disk(&sources, room).await {
        return Ok(false);
    }
    let mut args: Vec<std::ffi::OsString> = vec!["-a".into(), "--reflink=auto".into()];
    if parts.is_none() {
        args.push("-T".into());
        args.push("--".into());
        args.push(live.into());
        args.push(saved.into());
    } else {
        tokio::fs::create_dir(saved).await?;
        let meta = tokio::fs::metadata(live).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::os::unix::fs::chown(saved, Some(meta.uid()), Some(meta.gid()))?;
        }
        tokio::fs::set_permissions(saved, meta.permissions()).await?;
        if sources.is_empty() {
            return Ok(true);
        }
        args.push("-t".into());
        args.push(saved.into());
        args.push("--".into());
        args.extend(sources.into_iter().map(PathBuf::into_os_string));
    }
    exec::run("cp", &args).await?;
    Ok(true)
}

async fn link_artifact(live: &std::path::Path, saved: &std::path::Path) -> AgentResult<()> {
    exec::run("cp", [std::ffi::OsStr::new("-al"), live.as_os_str(), saved.as_os_str()])
        .await
        .map(|_| ())
}

impl ArtifactSnapshot {
    pub(crate) async fn take(app: &str, source_dir: &str, task: &crate::ipc::tasks::TaskHandle) -> Self {
        let dir = PathBuf::from(format!("{BUILD_SNAPSHOT_BASE}/{app}"));
        Self::take_in(dir, source_dir, task).await
    }

    async fn take_in(dir: PathBuf, source_dir: &str, task: &crate::ipc::tasks::TaskHandle) -> Self {
        let source = PathBuf::from(source_dir);
        let live = PinnedDir::open(&source);
        if let Err(e) = &live {
            task.log(format!("could not save the current build ({e}); a failed build cannot be undone"));
        }
        let mut snap = ArtifactSnapshot {
            source_dir: source,
            live: live.ok(),
            dir: dir.clone(),
            names: Vec::new(),
            commit: None,
        };
        let Some(pinned) = snap.live.clone() else {
            return snap;
        };
        snap.recover_interrupted(task).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        if let Err(e) = fs_atomic::ensure_dir(&dir, 0o700).await {
            task.log(format!("could not save the current build ({e}); a failed build cannot be undone"));
            return snap;
        }
        for name in RUNTIME_ARTIFACT_DIRS {
            let live = pinned.join(name);
            let is_dir = tokio::fs::symlink_metadata(&live)
                .await
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if !is_dir {
                continue;
            }
            match Self::save_artifact(name, &live, &dir.join(name), task).await {
                Ok(()) => snap.names.push(name),
                Err(e) => {
                    let _ = tokio::fs::remove_dir_all(dir.join(name)).await;
                    task.log(format!(
                        "could not save {} ({e}); a failed build cannot restore it",
                        snap.source_dir.join(name).display()
                    ));
                }
            }
        }
        let _ = tokio::fs::write(dir.join(SNAPSHOT_COMPLETE), source_dir.as_bytes()).await;
        if !snap.names.is_empty() {
            task.log(format!(
                "saved the current {} so a failed install or build can be undone",
                snap.names.join(", ")
            ));
        }
        snap
    }

    async fn save_artifact(
        name: &str,
        live: &std::path::Path,
        saved: &std::path::Path,
        task: &crate::ipc::tasks::TaskHandle,
    ) -> AgentResult<()> {
        if name == LINKED_ARTIFACT && link_artifact(live, saved).await.is_ok() {
            return Ok(());
        }
        let _ = tokio::fs::remove_dir_all(saved).await;
        if copy_artifact(live, saved).await? {
            return Ok(());
        }
        link_artifact(live, saved).await?;
        task.log(format!(
            "not enough free disk space for a separate copy of {name}: it is saved as links, which a build that rewrites files in place also changes"
        ));
        Ok(())
    }

    pub(crate) async fn separate_modules(&self, task: &crate::ipc::tasks::TaskHandle) {
        if !self.names.contains(&LINKED_ARTIFACT) {
            return;
        }
        let saved = self.dir.join(LINKED_ARTIFACT);
        let own = self.dir.join(".modules-copy");
        let linked = self.dir.join(".modules-linked");
        let separated = async {
            if !copy_artifact(&saved, &own).await? {
                return Ok(false);
            }
            tokio::fs::rename(&saved, &linked).await?;
            tokio::fs::rename(&own, &saved).await?;
            AgentResult::Ok(true)
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&linked).await;
        let _ = tokio::fs::remove_dir_all(&own).await;
        match separated {
            Ok(true) => {}
            Ok(false) => task.log(format!(
                "not enough free disk space for a separate copy of {LINKED_ARTIFACT}: packages changed in place cannot be undone"
            )),
            Err(e) => task.log(format!("could not make a separate copy of {LINKED_ARTIFACT}: {e}")),
        }
    }

    pub(crate) async fn hold_commit(&mut self, commit: Option<String>) {
        if let Some(c) = &commit {
            let _ = tokio::fs::write(self.dir.join(SNAPSHOT_COMMIT), c.as_bytes()).await;
        }
        self.commit = commit;
    }

    async fn mark_restarted(&self) {
        let _ = tokio::fs::write(self.dir.join(SNAPSHOT_RESTARTED), b"").await;
    }

    async fn checkout_moved(&self) -> bool {
        self.commit.is_some() && app_git::head_commit(&self.source_dir.to_string_lossy()).await != self.commit
    }

    async fn held_commit(dir: &std::path::Path) -> Option<String> {
        let text = tokio::fs::read_to_string(dir.join(SNAPSHOT_COMMIT)).await.ok()?;
        let commit = text.trim();
        app_git::is_commit(commit).then(|| commit.to_string())
    }

    async fn recover_interrupted(&mut self, task: &crate::ipc::tasks::TaskHandle) {
        if !self.dir.join(SNAPSHOT_COMPLETE).is_file() || self.dir.join(SNAPSHOT_RESTARTED).is_file() {
            return;
        }
        self.commit = Self::held_commit(&self.dir).await;
        for name in RUNTIME_ARTIFACT_DIRS {
            let saved = tokio::fs::symlink_metadata(self.dir.join(name))
                .await
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if saved {
                self.names.push(name);
            }
        }
        if !self.names.is_empty() || self.commit.is_some() {
            task.log("the last install or build was interrupted: putting back the build saved before it");
            self.restore(task).await;
        }
        self.names.clear();
        self.commit = None;
    }

    pub(crate) async fn restore(&self, task: &crate::ipc::tasks::TaskHandle) -> Restored {
        let _ = tokio::fs::remove_file(self.dir.join(SNAPSHOT_RESTARTED)).await;
        let Some(pinned) = self.live.as_ref().filter(|dir| dir.still_in_place()) else {
            task.log(format!(
                "{} is not the folder the build was saved from any more, so nothing was put back in it",
                self.source_dir.display()
            ));
            return Restored { build: false, checkout: app_git::Rollback::Stuck };
        };
        let mut ok = true;
        let mut cleared = Vec::new();
        for name in &self.names {
            let live = pinned.join(name);
            if tokio::fs::symlink_metadata(&live).await.is_ok() {
                if let Err(e) = tokio::fs::remove_dir_all(&live).await {
                    let shown = self.source_dir.join(name);
                    task.log(format!("could not remove the failed {}: {e}", shown.display()));
                    ok = false;
                    continue;
                }
            }
            cleared.push(name);
        }
        let checkout =
            app_git::roll_back(&self.source_dir.to_string_lossy(), self.commit.as_deref(), task).await;
        if checkout == app_git::Rollback::Stuck {
            self.remember_running_commit().await;
        }
        for name in cleared {
            let (saved, live) = (self.dir.join(name), pinned.join(name));
            let shown = self.source_dir.join(name).display().to_string();
            let _ = tokio::fs::remove_dir_all(&live).await;
            let moved = tokio::task::spawn_blocking(move || folder::put_in_place(&saved, &live)).await;
            if let Err(e) = moved.unwrap_or_else(|e| Err(std::io::Error::other(e))) {
                task.log(format!("could not restore {shown}: {e}"));
                ok = false;
            }
        }
        if ok {
            let _ = tokio::fs::remove_dir_all(&self.dir).await;
        }
        if !self.names.is_empty() {
            task.log(if ok {
                format!("restored the previous {}", self.names.join(", "))
            } else {
                "restoring the previous build was incomplete, see above".to_string()
            });
        }
        Restored { build: ok, checkout }
    }

    async fn remember_running_commit(&self) {
        let (Some(commit), Some(base), Some(app)) = (&self.commit, self.dir.parent(), self.dir.file_name()) else {
            return;
        };
        let file = base.join(RUNNING_COMMITS).join(app);
        if held_running_commit(&file).await.is_none() {
            let _ = fs_atomic::write(&file, commit.as_bytes(), 0o600).await;
        }
    }

    pub(crate) async fn discard(&self) {
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
    }

    async fn left_by_interrupted_run(dir: PathBuf, source_dir: &str) -> Option<Self> {
        if !dir.join(SNAPSHOT_COMPLETE).is_file() || !PathBuf::from(source_dir).is_dir() {
            return None;
        }
        let pinned = PinnedDir::open(std::path::Path::new(source_dir)).ok()?;
        let mut snap = ArtifactSnapshot {
            source_dir: PathBuf::from(source_dir),
            live: Some(pinned.clone()),
            commit: Self::held_commit(&dir).await,
            dir,
            names: Vec::new(),
        };
        let mut broken = !snap.dir.join(SNAPSHOT_RESTARTED).is_file() && snap.checkout_moved().await;
        for name in RUNTIME_ARTIFACT_DIRS {
            let saved = snap.dir.join(name);
            if !is_real_dir(&saved).await {
                continue;
            }
            snap.names.push(name);
            broken |= artifact_is_broken(name, &saved, &pinned.join(name)).await;
        }
        broken.then_some(snap)
    }
}

async fn is_real_dir(path: &std::path::Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

const ARTIFACT_DONE_FILES: &[(&str, &str)] = &[
    ("node_modules", ".package-lock.json"),
    (".next", "BUILD_ID"),
    (".next", "prerender-manifest.json"),
    (".output", "nitro.json"),
];

async fn artifact_is_broken(name: &str, saved: &std::path::Path, live: &std::path::Path) -> bool {
    if !is_real_dir(live).await || classify_dir(&live.display().to_string()).await != "populated" {
        return true;
    }
    for (dir, file) in ARTIFACT_DONE_FILES {
        if *dir == name && saved.join(file).exists() && !live.join(file).exists() {
            return true;
        }
    }
    false
}

const RECOVER_TASK_PREFIX: &str = "apps.recover:";

pub async fn recover_interrupted_builds(state: AppState) {
    let Ok(mut entries) = tokio::fs::read_dir(BUILD_SNAPSHOT_BASE).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if validate_name(&name).is_err() || docker_apps::is_docker_app(&name) {
            continue;
        }
        let Some(source_dir) = snapshot_source_dir(&entry.path()).await else {
            continue;
        };
        let Some(snapshot) = ArtifactSnapshot::left_by_interrupted_run(entry.path(), &source_dir).await else {
            continue;
        };
        if running_app_task(&state, &name).is_some() {
            continue;
        }
        let task = state.tasks.create(&format!("{RECOVER_TASK_PREFIX}{name}"));
        task.start();
        task.log(format!(
            "an install or build of {name} was interrupted when the agent stopped: \
             putting back what was saved before it in {source_dir}"
        ));
        let restored = snapshot.restore(&task).await.complete();
        tracing::info!(app = %name, complete = restored, "put back the build saved before an interrupted install or build");
        if restored {
            restart_on_restored_build(&state, &name, &task).await;
            task.log("done");
        }
        task.finish(restored);
    }
}

async fn snapshot_source_dir(dir: &std::path::Path) -> Option<String> {
    let recorded = tokio::fs::read_to_string(dir.join(SNAPSHOT_COMPLETE)).await.ok()?;
    let recorded = recorded.trim();
    (!recorded.is_empty() && validate_source_dir(recorded).is_ok()).then(|| recorded.to_string())
}

async fn restart_on_restored_build(state: &AppState, name: &str, task: &crate::ipc::tasks::TaskHandle) {
    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let meant_to_run = unit_prop(&unit, "UnitFileState").await == "enabled"
        && matches!(unit_prop(&unit, "ActiveState").await.as_str(), "active" | "activating" | "failed")
        && ensure_has_slot(state, name).await.is_ok();
    if !meant_to_run {
        return;
    }
    match app_systemctl(&["restart"], &unit).await {
        Ok(()) => task.log(format!("restarted {unit} on the restored build")),
        Err(e) => task.log(format!("could not restart {unit}: {e}")),
    }
}

async fn classify_dir(path: &str) -> String {
    match tokio::fs::metadata(path).await {
        Err(_) => "missing".to_string(),
        Ok(meta) if !meta.is_dir() => "missing".to_string(),
        Ok(_) => match tokio::fs::read_dir(path).await {
            Err(_) => "missing".to_string(),
            Ok(mut rd) => match rd.next_entry().await {
                Ok(Some(_)) => "populated".to_string(),
                _ => "empty".to_string(),
            },
        },
    }
}

#[derive(Serialize)]
pub struct SourceStateResp {
    pub state: String,
}

pub async fn source_state(
    Path(name): Path<String>,
) -> AgentResult<Json<SourceStateResp>> {
    validate_name(&name)?;
    let path = format!("{APPS_BASE_DIR}/{name}");
    Ok(Json(SourceStateResp {
        state: classify_dir(&path).await,
    }))
}

#[derive(Serialize)]
pub struct DeleteResp {
    pub ok: bool,
    pub folder_kept: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct DeleteQuery {
    #[serde(default)]
    pub wipe: bool,
}

pub async fn delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> AgentResult<Json<DeleteResp>> {
    validate_name(&name)?;
    if let Some((what, id)) = running_app_task(&state, &name) {
        return Err(AgentError::Conflict(format!(
            "{name} cannot be deleted while its {what} is running (task {id} on the Tasks page) - \
             wait for it to finish, then delete the app"
        )));
    }
    let docker = docker_apps::read_config(&name).await;
    let (subdomain, _, source_dir) = lookup_app(&state, &name).await.unwrap_or_default();
    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let _ = exec::run("systemctl", ["stop", &unit]).await;
    let _ = exec::run("systemctl", ["disable", &unit]).await;
    let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit}"));
    let _ = fs_atomic::remove_if_exists(&unit_path).await;
    let env_path = PathBuf::from(format!("/etc/vps-panel/apps/{name}.env"));
    let _ = fs_atomic::remove_if_exists(&env_path).await;
    remove_env_backups(std::path::Path::new("/etc/vps-panel/apps/env-backups"), &name).await;

    if !subdomain.is_empty() {
        remove_app_vhost(&name, &subdomain).await;
    }
    let _ = exec::run("systemctl", ["daemon-reload"]).await;
    let _ = exec::run("systemctl", ["reset-failed", &unit]).await;

    if let Some(spec) = &docker {
        docker_apps::remove_app(&name, spec, q.wipe).await;
        if spec.build.is_none() {
            return Ok(Json(DeleteResp { ok: true, folder_kept: None }));
        }
    }

    app_git::remove_mirror(&name).await;
    let _ = tokio::fs::remove_dir_all(format!("{BUILD_SNAPSHOT_BASE}/{name}")).await;
    forget_running_commit(&name).await;

    let mut folder_kept = None;
    if q.wipe {
        let dir = if !source_dir.is_empty() {
            source_dir
        } else {
            format!("{APPS_BASE_DIR}/{name}")
        };
        if PathBuf::from(&dir).is_dir() {
            folder_kept = wipe_app_dir(&dir).await.err().map(|e| e.to_string());
        }
    }

    Ok(Json(DeleteResp { ok: true, folder_kept }))
}

async fn wipe_app_dir(dir: &str) -> AgentResult<()> {
    if !is_wipeable_app_dir(dir) {
        return Err(AgentError::Invalid(format!(
            "{dir} is not inside {APPS_BASE_DIR}, and the panel only removes folders from there"
        )));
    }
    folder::remove_folder(std::path::Path::new(dir)).await
}

async fn remove_env_backups(dir: &std::path::Path, name: &str) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let prefix = format!("{name}.env.");
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file = entry.file_name().to_string_lossy().into_owned();
        let own = file
            .strip_prefix(&prefix)
            .is_some_and(|stamp| !stamp.is_empty() && stamp.chars().all(|c| c.is_ascii_alphanumeric()));
        if own {
            let _ = fs_atomic::remove_if_exists(&entry.path()).await;
        }
    }
}

fn is_wipeable_app_dir(dir: &str) -> bool {
    dir.strip_prefix(APPS_BASE_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| {
            let rest = rest.trim_end_matches('/');
            !rest.is_empty() && rest.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        })
}

pub async fn start(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<OkResponse>> {
    validate_name(&name)?;
    ensure_has_slot(&state, &name).await?;
    app_systemctl(&["enable", "--now"], &format!("{VPS_APP_PREFIX}{name}.service")).await?;
    crate::transfer::source::switched_by_a_person(&name).await;
    Ok(Json(OkResponse::default()))
}

pub async fn stop(Path(name): Path<String>) -> AgentResult<Json<OkResponse>> {
    validate_name(&name)?;
    exec::run("systemctl", ["disable", "--now", &format!("{VPS_APP_PREFIX}{name}.service")]).await?;
    crate::transfer::source::switched_by_a_person(&name).await;
    Ok(Json(OkResponse::default()))
}

pub async fn restart(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<OkResponse>> {
    validate_name(&name)?;
    ensure_has_slot(&state, &name).await?;
    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let _ = exec::run("systemctl", ["enable", &unit]).await;
    app_systemctl(&["restart"], &unit).await?;
    Ok(Json(OkResponse::default()))
}

pub async fn update(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<TaskAccepted>> {
    validate_name(&name)?;
    lookup_app(&state, &name).await.ok_or(AgentError::NotFound)?;
    if let Some(task_id) = super::app_update_queue::join(&state, &name)? {
        return Ok(Json(TaskAccepted { task_id }));
    }
    let job = prepare_update(&state, &name, true).await?;
    let task = state.tasks.create(&format!("apps.update:{name}"));
    let task_id = task.id.clone();
    tokio::spawn(job.run(task));
    Ok(Json(TaskAccepted { task_id }))
}

pub(crate) struct UpdateJob {
    cfg: std::sync::Arc<crate::config::Config>,
    name: String,
    after: AfterUpdate,
    repo_url: Option<String>,
    node: Option<NodeJob>,
}

struct NodeJob {
    source_dir: String,
    unit: String,
    before_restart: Option<super::app_command::BeforeRestart>,
}

pub(crate) async fn prepare_update(state: &AppState, name: &str, by_hand: bool) -> AgentResult<UpdateJob> {
    let (_, _, source_dir) = lookup_app(state, name)
        .await
        .ok_or(AgentError::NotFound)?;
    let mut job = UpdateJob {
        cfg: state.config.clone(),
        name: name.to_string(),
        after: AfterUpdate::new(state, name, by_hand).await,
        repo_url: stored_repo_url(state, name),
        node: None,
    };
    if docker_apps::is_docker_app(name) {
        refuse_if_app_task_running(state, name)?;
        return Ok(job);
    }
    if source_dir.is_empty() {
        return Err(AgentError::Invalid(
            "app has no recorded source_dir".into(),
        ));
    }
    let src = PathBuf::from(&source_dir);
    if !src.join(".git").is_dir() {
        return Err(AgentError::Invalid(format!(
            "source_dir {source_dir} is not a git checkout - nothing to pull"
        )));
    }
    if let Some(url) = job.repo_url.as_deref() {
        check_repo_url(url)?;
    }
    let before_restart = match stored_before_restart(&state.panel_db, name)? {
        Some(command) => Some(super::app_command::BeforeRestart::new(&state.config, &command)?),
        None => None,
    };
    refuse_if_app_task_running(state, name)?;
    job.node = Some(NodeJob {
        source_dir,
        unit: format!("{VPS_APP_PREFIX}{name}.service"),
        before_restart,
    });
    Ok(job)
}

impl UpdateJob {
    pub(crate) async fn run(self, task: crate::ipc::tasks::TaskHandle) -> bool {
        task.start();
        protect_apps_root().await;
        let result = match &self.node {
            None => {
                Box::pin(docker_apps::run_update(
                    &self.cfg,
                    &self.name,
                    &self.after,
                    self.repo_url.as_deref(),
                    &task,
                ))
                .await
            }
            Some(node) => {
                Box::pin(run_app_update(
                    &self.cfg,
                    &self.name,
                    node,
                    self.repo_url.as_deref(),
                    &self.after,
                    &task,
                ))
                .await
            }
        };
        match result {
            Ok(()) => {
                task.log("done");
                task.finish(true);
                true
            }
            Err(e) => {
                task.log(format!("error: {e}"));
                task.finish(false);
                false
            }
        }
    }
}

pub(crate) fn refuse_if_app_task_running(state: &AppState, name: &str) -> AgentResult<()> {
    if let Some((what, _)) = running_app_task(state, name) {
        return Err(AgentError::Conflict(format!(
            "a {what} of {name} is already running - wait for it to finish"
        )));
    }
    Ok(())
}

pub(crate) fn running_app_task(state: &AppState, name: &str) -> Option<(&'static str, String)> {
    [
        ("deploy", format!("apps.create:{name}")),
        ("update", format!("apps.update:{name}")),
        ("command run", format!("{}{name}", super::app_command::COMMAND_TASK_PREFIX)),
        ("build recovery", format!("{RECOVER_TASK_PREFIX}{name}")),
    ]
    .into_iter()
    .find_map(|(what, kind)| state.tasks.live_task_id(&kind).map(|id| (what, id)))
}

async fn run_app_update(
    cfg: &crate::config::Config,
    name: &str,
    job: &NodeJob,
    repo_url: Option<&str>,
    after: &AfterUpdate,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    let (source_dir, unit) = (job.source_dir.as_str(), job.unit.as_str());
    let was_active = unit_prop(unit, "ActiveState").await == "active";
    PinnedDir::open(std::path::Path::new(source_dir))?;

    let mut snapshot = ArtifactSnapshot::take(name, source_dir, task).await;
    normalize_checkout_owner(cfg, source_dir).await;
    snapshot.hold_commit(app_git::head_commit(source_dir).await).await;
    if let Err(e) = pull_checkout(cfg, name, source_dir, repo_url, task).await {
        snapshot.discard().await;
        return Err(e);
    }
    if !has_lockfile(source_dir).await {
        snapshot.separate_modules(task).await;
    }
    let build_env = build_env_for(name).await;
    if let Err(e) = install_and_build(cfg, source_dir, &build_env, task).await {
        task.log(format!("install/build failed: {e}"));
        let restored = snapshot.restore(task).await;
        restart_on_previous_build(unit, was_active, after, task).await;
        return Err(AgentError::Other(anyhow::anyhow!(
            "update failed and was rolled back to the previous build: {e}{}",
            restored.checkout.sentence()
        )));
    }

    if let Some(command) = &job.before_restart {
        if let Err(e) = command.run(name, source_dir, task).await {
            task.log(format!("the command to run before restart failed: {e}"));
            let restored = snapshot.restore(task).await;
            restart_on_previous_build(unit, was_active, after, task).await;
            return Err(AgentError::Other(anyhow::anyhow!(
                "the command to run before restart failed, so the new version was not started and the previous build was put back: {e}{}",
                restored.checkout.sentence()
            )));
        }
    }

    let Some(port) = after.port_to_start(task).await else {
        snapshot.discard().await;
        forget_running_commit(name).await;
        return Ok(());
    };
    task.log(format!("restarting {unit}"));
    snapshot.mark_restarted().await;
    let up = match app_systemctl(&["restart"], unit).await {
        Ok(()) => {
            task.log(format!(
                "waiting for port {port}, then {APP_STABLE_SECS}s to confirm the new version stays up"
            ));
            verify_app_up(unit, port, BIND_WAIT).await
        }
        Err(e) => Err(format!("{unit} could not be restarted: {e}")),
    };
    match up {
        Ok(()) => {
            snapshot.discard().await;
            forget_running_commit(name).await;
            task.log("restarted; the new version is up");
            Ok(())
        }
        Err(reason) => {
            task.log(format!("=== {reason} ==="));
            log_journal_tail(unit, 60, task).await;
            if snapshot.names.is_empty() && !snapshot.checkout_moved().await {
                snapshot.discard().await;
                return Err(AgentError::Other(anyhow::anyhow!(
                    "{reason}; there was no previous build to roll back to"
                )));
            }
            task.log("rolling back to the previous build");
            let restored = snapshot.restore(task).await;
            let rollback = if !after.ran_before() {
                after.stop_again().await.to_string()
            } else if !after.still_wanted().await {
                "the app was stopped meanwhile, so the previous build is back but not started".to_string()
            } else {
                let _ = app_systemctl(&["restart"], unit).await;
                match verify_app_up(unit, port, BIND_WAIT).await {
                    Ok(()) => "the previous build is running again".to_string(),
                    Err(e) => format!("the previous build did not come back up either: {e}"),
                }
            };
            Err(AgentError::Other(anyhow::anyhow!(
                "the new version did not stay up ({reason}); {rollback}{}",
                restored.checkout.sentence()
            )))
        }
    }
}

async fn restart_on_previous_build(
    unit: &str,
    was_active: bool,
    after: &AfterUpdate,
    task: &crate::ipc::tasks::TaskHandle,
) {
    if !was_active || !after.still_wanted().await {
        return;
    }
    match app_systemctl(&["restart"], unit).await {
        Ok(()) => task.log(format!("restarted {unit} on the previous build")),
        Err(e) => task.log(format!("could not restart {unit}: {e}")),
    }
}

pub(crate) async fn pull_checkout(
    cfg: &crate::config::Config,
    name: &str,
    source_dir: &str,
    repo_url: Option<&str>,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    normalize_checkout_owner(cfg, source_dir).await;
    drop_own_lockfile(source_dir, task).await;
    let owner = app_git::owner_of(std::path::Path::new(source_dir))?;
    let url = match repo_url {
        Some(u) => {
            check_repo_url(u)?;
            Some(u.to_string())
        }
        None => legacy_fetch_url(name, owner.as_ref(), source_dir).await,
    };
    task.log(format!("pulling latest in {source_dir}"));
    match url {
        Some(url) => {
            let mirror =
                app_git::update_mirror(name, &url, owner.as_ref().map(|o| o.gid), Some(task)).await?;
            app_git::point_origin_at_mirror(owner.as_ref(), source_dir, &mirror).await?;
            app_git::owner_git_logged(
                owner.as_ref(),
                Some(source_dir),
                Some(&mirror),
                &["pull", "--ff-only"],
                task,
            )
            .await?;
        }
        None => {
            task.log("no Repository URL: pulling from the checkout's own origin as its owner");
            app_git::owner_git_logged(owner.as_ref(), Some(source_dir), None, &["pull", "--ff-only"], task)
                .await?;
        }
    }
    give_to_apps(cfg, source_dir).await
}

async fn install_and_build(
    cfg: &crate::config::Config,
    source_dir: &str,
    build_env: &[(String, String)],
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    install_packages(cfg, source_dir, task).await?;
    run_build(cfg, source_dir, build_env, task).await
}

async fn install_packages(
    cfg: &crate::config::Config,
    source_dir: &str,
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    give_to_apps(cfg, source_dir).await?;
    let mut args = vec!["--prefix", source_dir];
    if has_lockfile(source_dir).await {
        task.log("installing deps (npm ci)");
        args.push("ci");
    } else if PathBuf::from(source_dir).join("package.json").is_file() {
        task.log("installing deps (npm install)");
        args.push("install");
        if app_git::tracks_file(source_dir, LOCKFILE).await == Some(false) {
            args.push("--no-package-lock");
        }
    } else {
        task.log("no package.json - skipping npm install");
        return Ok(());
    }
    args.extend(["--no-audit", "--no-fund"]);
    run_npm(cfg, source_dir, &args, &[], task).await?;
    give_to_apps(cfg, source_dir).await
}

async fn run_build(
    cfg: &crate::config::Config,
    source_dir: &str,
    build_env: &[(String, String)],
    task: &crate::ipc::tasks::TaskHandle,
) -> AgentResult<()> {
    let package = tokio::fs::read_to_string(PathBuf::from(source_dir).join("package.json")).await;
    let has_build = package
        .ok()
        .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
        .is_some_and(|json| json["scripts"]["build"].is_string());
    if !has_build {
        task.log("no `build` script in package.json - skipping build step");
        return Ok(());
    }
    task.log("running npm run build");
    give_to_apps(cfg, source_dir).await?;
    run_npm(cfg, source_dir, &["--prefix", source_dir, "run", "build"], build_env, task).await?;
    give_to_apps(cfg, source_dir).await
}

async fn give_to_apps(cfg: &crate::config::Config, dir: &str) -> AgentResult<()> {
    if cfg.apps_uid != 0 {
        PinnedDir::open(std::path::Path::new(dir))?.give_to(cfg.apps_uid, cfg.apps_gid).await;
    }
    Ok(())
}

#[derive(Serialize)]
pub struct PatchEnvResp {
    pub ok: bool,
    pub restarted: bool,
}

pub async fn patch_env(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<PatchEnv>,
) -> AgentResult<Json<PatchEnvResp>> {
    validate_name(&name)?;
    if req.env.is_empty() {
        return Err(AgentError::Invalid("env must contain at least one entry".into()));
    }
    validate_env_keys(&req.env)?;
    let env_path = PathBuf::from(format!("/etc/vps-panel/apps/{name}.env"));
    let docker = docker_apps::is_docker_app(&name);
    let guard = crate::handlers::agent_env::env_lock().await;
    let mut entries = parse_app_env(&read_app_env(&env_path).await?, docker);
    for kv in req.env {
        match entries.iter_mut().find(|e| e.key == kv.key) {
            Some(existing) => existing.value = kv.value,
            None => entries.push(kv),
        }
    }
    fs_atomic::ensure_dir(env_path.parent().unwrap(), 0o750).await?;
    fs_atomic::write(&env_path, render_app_env(&entries, docker).as_bytes(), 0o640).await?;
    if state.config.apps_gid != 0 {
        let _ = fs_atomic::chown_blocking(&env_path, 0, state.config.apps_gid);
    }
    drop(guard);
    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let has_unit = PathBuf::from(format!("/etc/systemd/system/{unit}")).is_file();
    let restarted = if has_unit && ensure_has_slot(&state, &name).await.is_ok() {
        app_systemctl(&["restart"], &unit).await?;
        true
    } else {
        false
    };
    Ok(Json(PatchEnvResp { ok: true, restarted }))
}

#[derive(Serialize)]
pub struct EnvResp {
    pub env: Vec<EnvKv>,
}

pub async fn get_env(Path(name): Path<String>) -> AgentResult<Json<EnvResp>> {
    validate_name(&name)?;
    let body = read_app_env(&PathBuf::from(format!("/etc/vps-panel/apps/{name}.env"))).await?;
    Ok(Json(EnvResp {
        env: parse_app_env(&body, docker_apps::is_docker_app(&name)),
    }))
}

async fn read_app_env(path: &std::path::Path) -> AgentResult<String> {
    match tokio::fs::read_to_string(path).await {
        Ok(body) => Ok(body),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(AgentError::Io(std::io::Error::new(
            e.kind(),
            format!("the saved environment variables could not be read: {e}"),
        ))),
    }
}

pub async fn list_env_files(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<EnvFilesResp>> {
    validate_name(&name)?;
    let source_dir = resolve_source_dir(&state, &name).await?;
    let root = PathBuf::from(&source_dir);
    PinnedDir::open(&root)?;

    let mut files: Vec<EnvFileEntry> = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
    'outer: while let Some((dir, depth)) = stack.pop() {
        let Ok(pinned) = PinnedDir::open(&dir) else {
            continue;
        };
        let Ok(mut rd) = tokio::fs::read_dir(pinned.join(".")).await else {
            continue;
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let Ok(ft) = entry.file_type().await else {
                continue;
            };
            let fname = entry.file_name();
            let fname = fname.to_string_lossy();
            if ft.is_dir() {
                if depth + 1 > ENV_SCAN_MAX_DEPTH
                    || ENV_SCAN_IGNORE_DIRS.contains(&fname.as_ref())
                {
                    continue;
                }
                stack.push((dir.join(entry.file_name()), depth + 1));
            } else if ft.is_file() && fname.starts_with(".env") {
                if files.len() >= ENV_SCAN_MAX_RESULTS {
                    truncated = true;
                    break 'outer;
                }
                let abs = dir.join(entry.file_name());
                let size = entry.metadata().await.map(|m| m.len()).unwrap_or(0);
                let (content, too_large) = if size > ENV_FILE_MAX_INLINE {
                    (String::new(), true)
                } else {
                    let bytes = read_plain_file(&abs, ENV_FILE_MAX_INLINE).unwrap_or_default();
                    (String::from_utf8_lossy(&bytes).into_owned(), false)
                };
                let rel = abs
                    .strip_prefix(&root)
                    .unwrap_or(&abs)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push(EnvFileEntry {
                    path: rel,
                    abs_path: abs.to_string_lossy().into_owned(),
                    size,
                    content,
                    too_large,
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Json(EnvFilesResp {
        source_dir,
        files,
        truncated,
    }))
}

pub async fn save_env_file(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<SaveEnvFile>,
) -> AgentResult<Json<SaveEnvFileResp>> {
    validate_name(&name)?;
    if req.content.len() > ENV_FILE_MAX_WRITE {
        return Err(AgentError::Invalid(format!(
            "env file too large ({} bytes); max is {ENV_FILE_MAX_WRITE}",
            req.content.len()
        )));
    }
    let source_dir = resolve_source_dir(&state, &name).await?;
    let rel = validate_env_rel_path(&req.path)?;
    let target = PathBuf::from(&source_dir).join(&rel);

    let mode = existing_file_mode(&target).await.unwrap_or(0o640);
    fs_atomic::write(&target, req.content.as_bytes(), mode).await?;

    if let Some((uid, gid)) = dir_owner(&PathBuf::from(&source_dir)).await {
        let _ = fs_atomic::chown_blocking(&target, uid, gid);
    }

    let restarted = if req.restart {
        restart_unit_for(&state, &name).await
    } else {
        None
    };
    Ok(Json(SaveEnvFileResp {
        ok: true,
        restarted,
    }))
}

pub async fn delete_env_file(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<DeleteEnvFile>,
) -> AgentResult<Json<SaveEnvFileResp>> {
    validate_name(&name)?;
    let source_dir = resolve_source_dir(&state, &name).await?;
    let rel = validate_env_rel_path(&req.path)?;
    let target = PathBuf::from(&source_dir).join(&rel);
    remove_env_file(&target).await?;
    let restarted = if req.restart {
        restart_unit_for(&state, &name).await
    } else {
        None
    };
    Ok(Json(SaveEnvFileResp {
        ok: true,
        restarted,
    }))
}

async fn remove_env_file(target: &std::path::Path) -> AgentResult<()> {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name().and_then(|n| n.to_str())) else {
        return Err(AgentError::NotFound);
    };
    if !parent.is_dir() {
        return Err(AgentError::NotFound);
    }
    let file = PinnedDir::open(parent)?;
    let file = (file.join(name), file);
    match tokio::fs::symlink_metadata(&file.0).await {
        Ok(m) if m.is_file() => tokio::fs::remove_file(&file.0).await.map_err(AgentError::Io),
        Ok(_) => Err(AgentError::Invalid("target is not a regular file".into())),
        Err(_) => Err(AgentError::NotFound),
    }
}

pub async fn set_entrypoint(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<SetEntrypoint>,
) -> AgentResult<Json<SetEntrypointResp>> {
    validate_name(&name)?;
    if docker_apps::is_docker_app(&name) {
        return Err(AgentError::Invalid(
            "a Docker app runs its image's own command - change the image instead".into(),
        ));
    }
    let exec = clean_exec_start(&req.exec_start)?;
    refuse_if_app_task_running(&state, &name)?;

    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit}"));
    let body = tokio::fs::read_to_string(&unit_path)
        .await
        .map_err(|_| AgentError::NotFound)?;

    let mut replaced = false;
    let mut lines: Vec<String> = Vec::new();
    for line in body.lines() {
        if line.starts_with("ExecStart=") {
            lines.push(format!("ExecStart={exec}"));
            replaced = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced {
        return Err(AgentError::Invalid(
            "unit file has no ExecStart line to update".into(),
        ));
    }
    let mut new_body = lines.join("\n");
    new_body.push('\n');
    fs_atomic::write(&unit_path, new_body.as_bytes(), 0o644).await?;

    exec::run("systemctl", ["daemon-reload"]).await?;
    let restarted = ensure_has_slot(&state, &name).await.is_ok();
    if restarted {
        app_systemctl(&["restart"], &unit).await?;
    }
    Ok(Json(SetEntrypointResp { ok: true, restarted }))
}

#[derive(Deserialize)]
pub struct SetRouting {
    pub subdomain: Option<String>,
    pub port: Option<u16>,
    #[serde(default)]
    pub port_change: bool,
}

#[derive(Serialize)]
pub struct SetRoutingResp {
    pub ok: bool,
    pub state: String,
    pub bound: bool,
    pub log: Vec<String>,
}

const ROUTING_BIND_WAIT_SECS: u64 = 45;

pub async fn set_routing(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<SetRouting>,
) -> AgentResult<Json<SetRoutingResp>> {
    validate_name(&name)?;
    let unit = format!("{VPS_APP_PREFIX}{name}.service");
    let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit}"));
    let unit_body = tokio::fs::read_to_string(&unit_path)
        .await
        .map_err(|_| AgentError::NotFound)?;
    refuse_if_app_task_running(&state, &name)?;
    let (old_subdomain, recorded_port, _) = lookup_app(&state, &name).await.unwrap_or_default();
    let old_port = unit_port(&unit_body).unwrap_or(recorded_port);

    let target = match (req.subdomain.as_deref(), req.port) {
        (None, None) => None,
        (Some(sub), Some(port)) => {
            let sub = sub.trim().to_lowercase();
            if !is_safe_subdomain(&sub) {
                return Err(AgentError::Invalid("invalid subdomain".into()));
            }
            check_port(port)?;
            let site_vhost = format!("/etc/nginx/sites-available/site-{sub}");
            if !PathBuf::from(&site_vhost).exists() {
                return Err(AgentError::Invalid(format!(
                    "no port-mode site for {sub} - create it on /domains first"
                )));
            }
            names::refuse_taken_name(&state.config.panel_host, &name, &sub).await?;
            Some((sub, port))
        }
        _ => {
            return Err(AgentError::Invalid(
                "subdomain and port must be given together, or both null to unassign".into(),
            ))
        }
    };

    let was_up = is_up(&unit).await;
    let start = !req.port_change || was_up;
    let served = req.port_change && was_up && port_answers(old_port).await;
    let env_file = PathBuf::from(format!("/etc/vps-panel/apps/{name}.env"));
    let old_env = tokio::fs::read(&env_file).await.ok();
    let _ = exec::run("systemctl", ["stop", &unit]).await;

    if let Some((_, port)) = &target {
        if !port_gets_free(*port).await {
            if was_up {
                let _ = app_systemctl(&["start"], &unit).await;
            }
            return Err(AgentError::Conflict(format!(
                "port {port} is already in use by something else"
            )));
        }
    }

    let leaving_old = !old_subdomain.is_empty()
        && match &target {
            Some((sub, _)) => sub != &old_subdomain,
            None => true,
        };
    if leaving_old {
        remove_app_vhost(&name, &old_subdomain).await;
    }

    let Some((_, port)) = target else {
        exec::run("systemctl", ["disable", &unit]).await?;
        return Ok(Json(SetRoutingResp {
            ok: true,
            state: "unassigned".into(),
            bound: false,
            log: Vec::new(),
        }));
    };

    let docker = docker_apps::read_config(&name).await;
    let mut up = match adopt_port(&state, &name, &unit, &unit_body, (old_port, port), docker.as_ref(), start).await {
        Ok(()) if !start => {
            return Ok(Json(SetRoutingResp {
                ok: true,
                state: "stopped".into(),
                bound: false,
                log: Vec::new(),
            }))
        }
        Ok(()) => Ok(()),
        Err(e) if req.port_change => Err(e.to_string()),
        Err(e) => return Err(e),
    };
    if up.is_ok() {
        up = verify_routed(&unit, port, docker.is_some()).await;
    }
    let bound = up.is_ok();
    let mut log = Vec::new();
    if let Err(reason) = up {
        log.push(reason);
        if let Ok(out) = exec::run(
            "journalctl",
            ["-u", &unit, "-n", "40", "--no-pager", "--output=short-iso"],
        )
        .await
        {
            log.extend(out.stdout.lines().map(str::to_string));
        }
        if served {
            let back = go_back_to_port(&state.config, &unit, &unit_path, &unit_body, &env_file, old_env.as_deref()).await;
            let back = match back {
                Ok(()) => verify_routed(&unit, old_port, docker.is_some()).await,
                Err(e) => Err(e.to_string()),
            };
            if let Err(reason) = &back {
                log.insert(1, format!("back on port {old_port}: {reason}"));
            }
            return Ok(Json(SetRoutingResp {
                ok: true,
                state: "kept".into(),
                bound: back.is_ok(),
                log,
            }));
        }
        let _ = exec::run("systemctl", ["disable", "--now", &unit]).await;
    }

    Ok(Json(SetRoutingResp {
        ok: true,
        state: "assigned".into(),
        bound,
        log,
    }))
}

async fn port_answers(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

async fn adopt_port(
    state: &AppState,
    name: &str,
    unit: &str,
    unit_body: &str,
    (old_port, port): (u16, u16),
    docker: Option<&docker_apps::DockerSpec>,
    start: bool,
) -> AgentResult<()> {
    if port != old_port {
        match docker {
            Some(spec) => docker_apps::write_unit(name, port, spec).await?,
            None => {
                let unit_path = PathBuf::from(format!("/etc/systemd/system/{unit}"));
                write_unit_port(&unit_path, unit_body, port).await?;
                rewrite_env_file_port(&state.config, name, port).await?;
            }
        }
        exec::run("systemctl", ["daemon-reload"]).await?;
    }
    if start {
        app_systemctl(&["enable", "--now"], unit).await?;
    }
    Ok(())
}

async fn verify_routed(unit: &str, port: u16, docker: bool) -> Result<(), String> {
    if docker {
        docker_apps::verify_up(unit, port).await
    } else {
        verify_app_up(unit, port, Duration::from_secs(ROUTING_BIND_WAIT_SECS)).await
    }
}

async fn go_back_to_port(
    cfg: &crate::config::Config,
    unit: &str,
    unit_path: &std::path::Path,
    unit_body: &str,
    env_file: &std::path::Path,
    old_env: Option<&[u8]>,
) -> AgentResult<()> {
    let _ = exec::run("systemctl", ["stop", unit]).await;
    fs_atomic::write(unit_path, unit_body.as_bytes(), 0o644).await?;
    if let Some(body) = old_env {
        fs_atomic::write(env_file, body, 0o640).await?;
        if cfg.apps_uid != 0 {
            let _ = fs_atomic::chown_blocking(env_file, 0, cfg.apps_gid);
        }
    }
    exec::run("systemctl", ["daemon-reload"]).await?;
    app_systemctl(&["start"], unit).await
}

async fn ensure_has_slot(state: &AppState, name: &str) -> AgentResult<()> {
    if let Some((_, 0, _)) = lookup_app(state, name).await {
        return Err(AgentError::Conflict(format!(
            "{name} has no domain assigned - pick one on /apps/{name} first"
        )));
    }
    Ok(())
}

async fn remove_app_vhost(name: &str, subdomain: &str) {
    let avail = PathBuf::from(format!("/etc/nginx/sites-available/{subdomain}"));
    let Ok(body) = tokio::fs::read_to_string(&avail).await else {
        return;
    };
    let marker = format!("# vps-app:{name}");
    if body.lines().next().map(str::trim) != Some(marker.as_str()) {
        return;
    }
    let _ = fs_atomic::remove_if_exists(&PathBuf::from(format!(
        "/etc/nginx/sites-enabled/{subdomain}"
    )))
    .await;
    let _ = fs_atomic::remove_if_exists(&avail).await;
    let _ = crate::handlers::redirects::remove_domain_files(subdomain).await;
    if nginx_handler::test_config().await.is_ok() {
        let _ = exec::run("systemctl", ["reload", "nginx"]).await;
    }
}

pub(crate) async fn write_unit_port(unit_path: &std::path::Path, body: &str, port: u16) -> AgentResult<()> {
    let mut lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in body.lines() {
        if line.starts_with("Environment=PORT=") {
            lines.push(format!("Environment=PORT={port}"));
            replaced = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced {
        let at = lines
            .iter()
            .position(|l| l.starts_with("EnvironmentFile="))
            .map_or(lines.len(), |i| i + 1);
        lines.insert(at, format!("Environment=PORT={port}"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    fs_atomic::write(unit_path, out.as_bytes(), 0o644).await
}

pub(crate) async fn rewrite_env_file_port(
    cfg: &crate::config::Config,
    name: &str,
    port: u16,
) -> AgentResult<()> {
    let env_path = PathBuf::from(format!("/etc/vps-panel/apps/{name}.env"));
    let Ok(body) = tokio::fs::read_to_string(&env_path).await else {
        return Ok(());
    };
    if !body.lines().any(|l| l.starts_with("PORT=")) {
        return Ok(());
    }
    let mut out = body
        .lines()
        .map(|l| {
            if l.starts_with("PORT=") {
                format!("PORT={port}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    fs_atomic::write(&env_path, out.as_bytes(), 0o640).await?;
    if cfg.apps_uid != 0 {
        let _ = fs_atomic::chown_blocking(&env_path, 0, cfg.apps_gid);
    }
    Ok(())
}

async fn resolve_source_dir(state: &AppState, name: &str) -> AgentResult<String> {
    if let Some((_, _, dir)) = lookup_app(state, name).await {
        if !dir.is_empty() && PathBuf::from(&dir).is_dir() {
            return Ok(dir);
        }
    }
    let fallback = format!("{APPS_BASE_DIR}/{name}");
    if PathBuf::from(&fallback).is_dir() {
        return Ok(fallback);
    }
    Err(AgentError::NotFound)
}

fn validate_env_rel_path(p: &str) -> AgentResult<PathBuf> {
    let p = p.trim();
    if p.is_empty() || p.len() > 256 {
        return Err(AgentError::Invalid(
            "env file path must be 1..256 characters".into(),
        ));
    }
    if p.starts_with('/') || p.contains('\\') {
        return Err(AgentError::Invalid(
            "env file path must be relative (no leading '/', no backslashes)".into(),
        ));
    }
    let segments: Vec<&str> = p.split('/').collect();
    if segments.len() > 4 {
        return Err(AgentError::Invalid(
            "env file path is too deep (max 4 segments)".into(),
        ));
    }
    for (i, seg) in segments.iter().enumerate() {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(AgentError::Invalid(format!(
                "invalid path segment {seg:?}"
            )));
        }
        if !seg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        {
            return Err(AgentError::Invalid(format!(
                "path segment {seg:?} has unsafe characters"
            )));
        }
        if i == segments.len() - 1 && !seg.starts_with(".env") {
            return Err(AgentError::Invalid(format!(
                "env file name must start with '.env' (got {seg:?})"
            )));
        }
    }
    Ok(PathBuf::from(p))
}

async fn restart_unit_for(state: &AppState, name: &str) -> Option<String> {
    let panel_unit = format!("{VPS_APP_PREFIX}{name}.service");
    if PathBuf::from(format!("/etc/systemd/system/{panel_unit}")).is_file() {
        if ensure_has_slot(state, name).await.is_err() {
            return None;
        }
        return app_systemctl(&["restart"], &panel_unit)
            .await
            .ok()
            .map(|_| panel_unit);
    }
    let (active, _) = external_service_status(name).await;
    if active.is_empty() {
        return None;
    }
    let ext_unit = format!("{name}.service");
    exec::run("systemctl", ["restart", &ext_unit])
        .await
        .ok()
        .map(|_| ext_unit)
}

#[cfg(unix)]
async fn existing_file_mode(path: &std::path::Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::symlink_metadata(path)
        .await
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
async fn existing_file_mode(_path: &std::path::Path) -> Option<u32> {
    None
}

#[cfg(unix)]
async fn dir_owner(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    tokio::fs::metadata(path).await.ok().map(|m| (m.uid(), m.gid()))
}

#[cfg(not(unix))]
async fn dir_owner(_path: &std::path::Path) -> Option<(u32, u32)> {
    None
}

pub(crate) fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn validate_env_keys(env: &[EnvKv]) -> AgentResult<()> {
    for kv in env {
        if !is_valid_env_key(&kv.key) {
            return Err(AgentError::Invalid(format!(
                "invalid env key {:?}: must match [A-Za-z_][A-Za-z0-9_]*",
                kv.key
            )));
        }
    }
    Ok(())
}

pub(crate) fn render_app_env(env: &[EnvKv], docker: bool) -> String {
    if docker {
        render_env_file(env)
    } else {
        render_unit_env_file(env)
    }
}

pub(crate) fn parse_app_env(body: &str, docker: bool) -> Vec<EnvKv> {
    if docker {
        parse_env_file(body)
    } else {
        parse_unit_env_file(body)
    }
}

fn unit_env_to_docker(body: &str) -> String {
    render_env_file(&parse_unit_env_file(body))
}

pub(crate) fn systemd_env_quote(value: &str) -> String {
    let plain = !value.contains(['\\', '\n'])
        && !value.starts_with(['\'', '"', ' ', '\t'])
        && !value.ends_with([' ', '\t']);
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn render_unit_env_file(env: &[EnvKv]) -> String {
    let mut out = String::new();
    for kv in env {
        out.push_str(&format!("{}={}\n", kv.key, systemd_env_quote(&kv.value.replace('\r', ""))));
    }
    out
}

pub(crate) fn parse_unit_env_file(body: &str) -> Vec<EnvKv> {
    #[derive(Clone, Copy, PartialEq)]
    enum S {
        PreKey,
        Key,
        PreValue,
        Value,
        ValueEscape,
        Single,
        Double,
        DoubleEscape,
        Comment,
        CommentEscape,
    }
    fn push(out: &mut Vec<EnvKv>, key: &mut String, value: &mut String) {
        let name = key.trim_end_matches([' ', '\t']);
        if is_valid_env_key(name) {
            out.push(EnvKv {
                key: name.to_string(),
                value: value.clone(),
            });
        }
        key.clear();
        value.clear();
    }
    let mut out = Vec::new();
    let mut state = S::PreKey;
    let mut key = String::new();
    let mut value = String::new();
    let mut trailing: Option<usize> = None;
    for c in body.chars() {
        let newline = c == '\n' || c == '\r';
        let space = newline || c == ' ' || c == '\t';
        match state {
            S::PreKey => {
                if c == '#' || c == ';' {
                    state = S::Comment;
                } else if !space {
                    state = S::Key;
                    key.push(c);
                }
            }
            S::Key => {
                if newline {
                    state = S::PreKey;
                    key.clear();
                } else if c == '=' {
                    state = S::PreValue;
                    trailing = None;
                } else {
                    key.push(c);
                }
            }
            S::PreValue => {
                if newline {
                    state = S::PreKey;
                    push(&mut out, &mut key, &mut value);
                } else if c == '\'' {
                    state = S::Single;
                } else if c == '"' {
                    state = S::Double;
                } else if c == '\\' {
                    state = S::ValueEscape;
                } else if !space {
                    state = S::Value;
                    value.push(c);
                }
            }
            S::Value => {
                if newline {
                    state = S::PreKey;
                    if let Some(at) = trailing.take() {
                        value.truncate(at);
                    }
                    push(&mut out, &mut key, &mut value);
                } else if c == '\\' {
                    state = S::ValueEscape;
                    trailing = None;
                } else {
                    if !space {
                        trailing = None;
                    } else if trailing.is_none() {
                        trailing = Some(value.len());
                    }
                    value.push(c);
                }
            }
            S::ValueEscape => {
                state = S::Value;
                if !newline {
                    value.push(c);
                }
            }
            S::Single => {
                if c == '\'' {
                    state = S::PreValue;
                } else {
                    value.push(c);
                }
            }
            S::Double => {
                if c == '"' {
                    state = S::PreValue;
                } else if c == '\\' {
                    state = S::DoubleEscape;
                } else {
                    value.push(c);
                }
            }
            S::DoubleEscape => {
                state = S::Double;
                if matches!(c, '"' | '\\' | '`' | '$') {
                    value.push(c);
                } else if c != '\n' {
                    value.push('\\');
                    value.push(c);
                }
            }
            S::Comment => {
                if c == '\\' {
                    state = S::CommentEscape;
                } else if newline {
                    state = S::PreKey;
                }
            }
            S::CommentEscape => {
                state = if newline { S::PreKey } else { S::Comment };
            }
        }
    }
    if !matches!(state, S::PreKey | S::Key | S::Comment | S::CommentEscape) {
        if state == S::Value {
            if let Some(at) = trailing {
                value.truncate(at);
            }
        }
        push(&mut out, &mut key, &mut value);
    }
    out
}

pub(crate) fn parse_env_file(body: &str) -> Vec<EnvKv> {
    body.lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            if line.trim_start().starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            is_valid_env_key(key).then(|| EnvKv {
                key: key.to_string(),
                value: value.to_string(),
            })
        })
        .collect()
}

pub(crate) async fn build_env_for(name: &str) -> Vec<(String, String)> {
    tokio::fs::read_to_string(format!("/etc/vps-panel/apps/{name}.env"))
        .await
        .map(|body| {
            parse_unit_env_file(&body)
                .into_iter()
                .map(|kv| (kv.key, kv.value))
                .collect()
        })
        .unwrap_or_default()
}

async fn existing_exec_start(unit_path: &std::path::Path) -> Option<String> {
    let body = tokio::fs::read_to_string(unit_path).await.ok()?;
    start_command_of(&body)
}

pub(crate) fn start_command_of(unit: &str) -> Option<String> {
    unit.lines()
        .find_map(|l| l.strip_prefix("ExecStart="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn render_env_file(env: &[EnvKv]) -> String {
    let mut out = String::new();
    for kv in env {
        let value = kv.value.replace('\n', "\\n").replace('\r', "");
        out.push_str(&format!("{}={}\n", kv.key, value));
    }
    out
}

pub(crate) async fn port_held_by_other(port: u16, own_unit: &str) -> bool {
    if !port_in_use(port).await {
        return false;
    }
    let body = tokio::fs::read_to_string(format!("/etc/systemd/system/{own_unit}"))
        .await
        .unwrap_or_default();
    !(unit_port(&body) == Some(port) && unit_prop(own_unit, "ActiveState").await == "active")
}

pub(crate) fn unit_port(unit_body: &str) -> Option<u16> {
    const PUBLISH: &str = "-p 127.0.0.1:";
    for line in unit_body.lines().map(str::trim) {
        if let Some(p) = line.strip_prefix("Environment=PORT=") {
            if let Ok(n) = p.trim().parse() {
                return Some(n);
            }
        }
        if let Some(i) = line.find(PUBLISH) {
            if let Some(n) = line[i + PUBLISH.len()..].split(':').next().and_then(|s| s.parse().ok()) {
                return Some(n);
            }
        }
    }
    None
}

async fn port_gets_free(port: u16) -> bool {
    for _ in 0..10 {
        if !port_in_use(port).await {
            return true;
        }
        sleep(Duration::from_millis(200)).await;
    }
    false
}

async fn port_in_use(port: u16) -> bool {
    use tokio::net::TcpListener;
    TcpListener::bind(("127.0.0.1", port)).await.is_err()
}

async fn dns_resolves_locally(host: &str) -> AgentResult<()> {
    use tokio::net::lookup_host;
    let addrs = lookup_host((host, 80))
        .await
        .map_err(AgentError::Io)?
        .collect::<Vec<_>>();
    if addrs.is_empty() {
        return Err(AgentError::Invalid("no DNS records resolved".into()));
    }
    Ok(())
}

pub(crate) fn stored_repo_url(state: &AppState, name: &str) -> Option<String> {
    state
        .panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT repo_url FROM apps WHERE name = ?1",
                rusqlite::params![name],
                |r| r.get::<_, Option<String>>(0),
            )
        })
        .ok()
        .flatten()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
}

fn stored_before_restart(db: &crate::db::PanelDb, name: &str) -> AgentResult<Option<String>> {
    let stored = db.with(|conn| {
        conn.query_row(
            "SELECT pre_restart_command FROM apps WHERE name = ?1",
            rusqlite::params![name],
            |r| r.get::<_, Option<String>>(0),
        )
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e if e.to_string().contains("no such column") => Ok(None),
            e => Err(e),
        })
    })?;
    Ok(stored.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()))
}

pub(crate) async fn normalize_checkout_owner(cfg: &crate::config::Config, dir: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if cfg.apps_uid == 0 || !dir.starts_with(&format!("{APPS_BASE_DIR}/")) {
            return;
        }
        let top_owned = std::fs::symlink_metadata(dir).map(|m| m.uid() == cfg.apps_uid).unwrap_or(true);
        if top_owned && app_git::owned_by(&format!("{dir}/.git"), cfg.apps_uid).await {
            return;
        }
        let _ = give_to_apps(cfg, dir).await;
    }
    #[cfg(not(unix))]
    {
        let _ = (cfg, dir);
    }
}

async fn fetch_url(state: &AppState, name: &str, owner: Option<&app_git::Owner>, dir: &str) -> Option<String> {
    match stored_repo_url(state, name) {
        Some(u) => Some(u),
        None => legacy_fetch_url(name, owner, dir).await,
    }
}

async fn legacy_fetch_url(name: &str, owner: Option<&app_git::Owner>, dir: &str) -> Option<String> {
    if let Some(u) = app_git::mirror_url(name).await {
        return Some(u);
    }
    let origin = app_git::owner_git(owner, Some(dir), None, &["remote", "get-url", "origin"])
        .await
        .ok()?
        .stdout
        .trim()
        .to_string();
    (is_safe_git_url(&origin) && misused_alias_hint(&origin).is_none()).then_some(origin)
}

pub(crate) async fn lookup_app(state: &AppState, name: &str) -> Option<(String, u16, String)> {
    let from_db: Option<(String, u16, String)> = state
        .panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT subdomain, port, source_dir FROM apps WHERE name = ?1",
                rusqlite::params![name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u16>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
        .ok()
        .flatten();
    if from_db.is_some() {
        return from_db;
    }

    let unit_path = std::path::PathBuf::from(format!(
        "/etc/systemd/system/{VPS_APP_PREFIX}{name}.service"
    ));
    let body = tokio::fs::read_to_string(&unit_path).await.ok()?;
    let mut port = 0u16;
    let mut workdir = String::new();
    for l in body.lines() {
        if let Some(v) = l.strip_prefix("Environment=PORT=") {
            port = v.parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("WorkingDirectory=") {
            workdir = v.to_string();
        }
    }
    let subdomain = scan_marker(name).await.unwrap_or_default();
    Some((subdomain, port, workdir))
}

async fn scan_marker(name: &str) -> Option<String> {
    let mut entries = tokio::fs::read_dir("/etc/nginx/sites-available").await.ok()?;
    let needle = format!("# vps-app:{name}\n");
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if let Ok(body) = tokio::fs::read_to_string(&path).await {
            if body.contains(&needle) {
                return path.file_name().map(|s| s.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn field(s: &str, key: &str) -> Option<String> {
    s.lines()
        .find_map(|l| l.strip_prefix(key))
        .map(|v| v.trim().to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_port_a_unit_runs_on() {
        use super::unit_port;
        assert_eq!(unit_port("[Service]\nEnvironment=NODE_ENV=production\nEnvironment=PORT=3005\n"), Some(3005));
        assert_eq!(
            unit_port("ExecStart=/usr/bin/docker run --rm --name vps-app-kuma -p 127.0.0.1:7010:3001 louislam/uptime-kuma:1"),
            Some(7010)
        );
        assert_eq!(unit_port("[Service]
ExecStart=/usr/bin/npm start
"), None);
    }

    use super::*;

    fn kv(key: &str, value: &str) -> EnvKv {
        EnvKv {
            key: key.into(),
            value: value.into(),
        }
    }

    #[test]
    fn a_unit_env_file_gives_the_app_the_value_it_was_given() {
        let env = vec![
            kv("PLAIN", "postgres://u:p@127.0.0.1:5432/db?sslmode=disable"),
            kv("EMPTY", ""),
            kv("JSON", r#"{"private_key":"-----BEGIN KEY-----\nMIIE\n","id":"x"}"#),
            kv("QUOTED", r#""in quotes""#),
            kv("APOSTROPHE", "'starts with one"),
            kv("INNER", "it's fine"),
            kv("BACKSLASH", r"C:\data\new"),
            kv("TRAILING", r"ends with \"),
            kv("SHELL", "$HOME `id` \"x\""),
            kv("SPACES", "  padded  "),
            kv("LINES", "-----BEGIN KEY-----\nMIIE\n-----END KEY-----\n"),
            kv("LAST", "still here"),
        ];
        let body = render_unit_env_file(&env);
        assert_eq!(parse_unit_env_file(&body), env);
        assert!(body.starts_with("PLAIN=postgres://u:p@127.0.0.1:5432/db?sslmode=disable\nEMPTY=\n"));
        assert!(body.contains("INNER=it's fine\n"));
        assert!(body.contains("BACKSLASH=\"C:\\\\data\\\\new\"\n"));
        assert_eq!(render_unit_env_file(&[kv("A", "x\r\ny")]), "A=\"x\ny\"\n");
    }

    #[test]
    fn an_older_env_file_reads_the_way_systemd_reads_it() {
        let body = "# comment\nA=\"x y\"\nB=it's\nC=a\\nb\nD=  padded \n\nE='single' \nBAD KEY=1\nF=\\\"q\n";
        assert_eq!(
            parse_unit_env_file(body),
            vec![kv("A", "x y"), kv("B", "it's"), kv("C", "anb"), kv("D", "padded"), kv("E", "single"), kv("F", "\"q")]
        );
        assert_eq!(parse_unit_env_file("A='oops\nB=2\n"), vec![kv("A", "oops\nB=2\n")]);
        assert_eq!(parse_app_env("A=\"x y\"\nC=a\\nb\n", true), vec![kv("A", "\"x y\""), kv("C", "a\\nb")]);
        assert_eq!(render_app_env(&[kv("A", "\"x\"\ny")], true), "A=\"x\"\\ny\n");
    }

    fn tracker() -> (tempfile::TempDir, crate::ipc::tasks::TaskTracker) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::PanelDb::open(&dir.path().join("panel.db")).unwrap();
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE tasks (id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL,
                 started_at TEXT NOT NULL, finished_at TEXT, log_blob TEXT NOT NULL DEFAULT '');",
            )
        })
        .unwrap();
        (dir, crate::ipc::tasks::TaskTracker::new(db))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_cut_short_by_an_agent_restart_gets_its_saved_artifacts_back() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        let module = src.join("node_modules/pkg/index.js");
        std::fs::create_dir_all(module.parent().unwrap()).unwrap();
        std::fs::write(&module, "good").unwrap();
        let source_dir = src.to_str().unwrap();

        let interrupted = ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await;
        assert_eq!(interrupted.names, ["node_modules"]);
        std::fs::remove_dir_all(src.join("node_modules")).unwrap();
        std::fs::create_dir_all(src.join("node_modules/half")).unwrap();
        drop(interrupted);

        let next = ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await;
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "good");
        assert!(!src.join("node_modules/half").exists());
        assert_eq!(next.names, ["node_modules"]);
        std::fs::remove_dir_all(src.join("node_modules")).unwrap();
        assert!(next.restore(&task).await.complete());
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "good");
        assert!(!snaps.exists());

        std::fs::create_dir_all(snaps.join("node_modules")).unwrap();
        let again = ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await;
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "good");
        again.discard().await;
        task.finish(true);
    }

    #[cfg(unix)]
    fn built_app(src: &std::path::Path, build: &str) {
        for (file, body) in [
            ("node_modules/.package-lock.json", "{}"),
            ("node_modules/pkg/index.js", build),
            (".next/BUILD_ID", build),
            (".next/prerender-manifest.json", "{}"),
            (".next/server/app.js", build),
        ] {
            let path = src.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_start_puts_back_the_build_an_interrupted_run_left_saved() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        built_app(&src, "good");
        let source_dir = src.to_str().unwrap();
        let module = src.join("node_modules/pkg/index.js");
        let page = src.join(".next/server/app.js");

        assert!(ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.is_none());

        drop(ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await);
        assert_eq!(snapshot_source_dir(&snaps).await.as_deref(), Some(source_dir));
        std::fs::remove_dir_all(src.join("node_modules")).unwrap();
        std::fs::create_dir_all(src.join("node_modules/half")).unwrap();
        let left = ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.unwrap();
        assert_eq!(left.names, ["node_modules", ".next"]);
        assert!(left.restore(&task).await.complete());
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "good");
        assert!(!src.join("node_modules/half").exists());
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "good");
        assert!(!snaps.exists());

        drop(ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await);
        std::fs::remove_dir_all(src.join(".next")).unwrap();
        std::fs::create_dir_all(src.join(".next/cache")).unwrap();
        std::fs::remove_file(&module).unwrap();
        std::fs::write(&module, "new").unwrap();
        let left = ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.unwrap();
        assert!(left.restore(&task).await.complete());
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "good");
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "good");

        drop(ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await);
        std::fs::remove_dir_all(src.join("node_modules")).unwrap();
        std::fs::remove_dir_all(src.join(".next")).unwrap();
        built_app(&src, "newer");
        assert!(ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.is_none());
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "newer");
        assert!(snaps.join("node_modules").is_dir(), "the snapshot waits for the next build");

        std::fs::remove_dir_all(src.join("node_modules")).unwrap();
        std::fs::write(snaps.join(SNAPSHOT_COMPLETE), "").unwrap();
        assert_eq!(snapshot_source_dir(&snaps).await, None);
        std::fs::remove_file(snaps.join(SNAPSHOT_COMPLETE)).unwrap();
        assert!(ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.is_none());
        task.finish(true);
    }

    #[test]
    fn the_command_before_restart_is_off_until_it_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::PanelDb::open(&dir.path().join("panel.db")).unwrap();
        assert!(stored_before_restart(&db, "web").is_err());
        db.with(|c| c.execute_batch("CREATE TABLE apps (name TEXT PRIMARY KEY); INSERT INTO apps VALUES ('web');")).unwrap();
        assert_eq!(stored_before_restart(&db, "web").unwrap(), None);
        db.with(|c| c.execute_batch("ALTER TABLE apps ADD COLUMN pre_restart_command TEXT;")).unwrap();
        assert_eq!(stored_before_restart(&db, "web").unwrap(), None);
        assert_eq!(stored_before_restart(&db, "gone").unwrap(), None);
        db.with(|c| c.execute("UPDATE apps SET pre_restart_command = ' npm run db:migrate '", [])).unwrap();
        assert_eq!(stored_before_restart(&db, "web").unwrap().as_deref(), Some("npm run db:migrate"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_saved_build_does_not_change_when_files_are_rewritten_in_place() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        built_app(&src, "good");
        std::fs::create_dir_all(src.join(".next/cache")).unwrap();
        std::fs::write(src.join(".next/cache/big"), "cache").unwrap();
        std::fs::create_dir_all(src.join("dist")).unwrap();
        std::fs::write(src.join("dist/main.js"), "good").unwrap();
        let module = src.join("node_modules/pkg/index.js");

        let snap = ArtifactSnapshot::take_in(snaps.clone(), src.to_str().unwrap(), &task).await;
        assert!(!snaps.join(".next/cache").exists());
        snap.separate_modules(&task).await;
        assert!(snaps.join("node_modules/pkg/index.js").exists());
        for file in [src.join("dist/main.js"), src.join(".next/server/app.js"), module.clone()] {
            std::fs::write(&file, "rewritten").unwrap();
        }
        assert!(snap.restore(&task).await.complete());
        for file in [src.join("dist/main.js"), src.join(".next/server/app.js"), module] {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "good", "{}", file.display());
        }
        assert!(!snaps.exists());
        task.finish(true);
    }

    #[cfg(unix)]
    fn commit_app(src: &std::path::Path, body: &str) -> String {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(src)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        std::fs::create_dir_all(src).unwrap();
        std::fs::write(src.join(".gitignore"), "node_modules\n.next\n.env\n").unwrap();
        std::fs::write(src.join("app.js"), body).unwrap();
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", body]);
        git(&["rev-parse", "HEAD"])
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_interrupted_update_puts_the_checkout_back_with_its_build() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        let source_dir = src.to_str().unwrap();
        let first = commit_app(&src, "one");
        std::fs::write(src.join(".env"), "SECRET=1").unwrap();
        built_app(&src, "good");

        let mut snap = ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await;
        snap.hold_commit(app_git::head_commit(source_dir).await).await;
        assert_eq!(snap.commit.as_deref(), Some(first.as_str()));
        assert!(ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.is_none());
        let second = commit_app(&src, "two");
        drop(snap);

        let left = ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.unwrap();
        let restored = left.restore(&task).await;
        assert_eq!(restored, Restored { build: true, checkout: app_git::Rollback::PutBack });
        assert_eq!(app_git::head_commit(source_dir).await.as_deref(), Some(first.as_str()));
        assert_eq!(std::fs::read_to_string(src.join("app.js")).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(src.join(".env")).unwrap(), "SECRET=1");
        assert_eq!(std::fs::read_to_string(src.join(".next/server/app.js")).unwrap(), "good");

        let mut snap = ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await;
        snap.hold_commit(app_git::head_commit(source_dir).await).await;
        let third = commit_app(&src, "three");
        assert_ne!(third, second);
        snap.mark_restarted().await;
        drop(snap);
        assert!(
            ArtifactSnapshot::left_by_interrupted_run(snaps.clone(), source_dir).await.is_none(),
            "the new version was already started"
        );
        ArtifactSnapshot::take_in(snaps.clone(), source_dir, &task).await.discard().await;
        assert_eq!(app_git::head_commit(source_dir).await.as_deref(), Some(third.as_str()));
        task.finish(true);
    }

    #[test]
    fn an_env_file_saved_before_a_first_docker_deploy_is_rewritten_for_docker() {
        let env = vec![
            kv("PLAIN", "postgres://u:p@127.0.0.1:5432/db"),
            kv("JSON", r#"{"key":"a\nb","id":"x"}"#),
            kv("QUOTED", r#""in quotes""#),
            kv("PATH_WIN", r"C:\data\new"),
            kv("SPACES", "  padded  "),
            kv("SHELL", "$HOME `id`"),
        ];
        let for_systemd = render_app_env(&env, false);
        assert!(for_systemd.contains(r#"JSON="{\"key\":\"a\\nb\",\"id\":\"x\"}""#), "{for_systemd}");
        assert_ne!(parse_app_env(&for_systemd, true), env);
        let for_docker = unit_env_to_docker(&for_systemd);
        assert_eq!(parse_app_env(&for_docker, true), env);
        assert_eq!(for_docker, render_app_env(&env, true));
        let plain = "A=1\nB=two words\n";
        assert_eq!(unit_env_to_docker(plain), plain);
        assert_eq!(unit_env_to_docker("K=\"line one\nline two\"\n"), "K=line one\\nline two\n");
    }

    #[test]
    fn npm_steps_are_named_without_their_options() {
        assert_eq!(npm_step_name(&["--prefix", "/srv/apps/web", "ci", "--no-audit", "--no-fund"]), "ci");
        assert_eq!(npm_step_name(&["--prefix", "/srv/apps/web", "run", "build"]), "run build");
        assert_eq!(npm_step_name(&["--prefix", "/srv/apps/web", "install", "--no-audit"]), "install");
    }

    #[test]
    fn app_units_are_recognised_by_name() {
        assert_eq!(app_name_of_unit("vps-app-shop.service"), Some("shop"));
        assert_eq!(app_name_of_unit("vps-app-shop-test.service"), Some("shop-test"));
        for other in ["vps-app-.service", "vps-app-.service.d", "nginx.service", "vps-app-shop.service.bak", "vps-app-Shop.service"] {
            assert_eq!(app_name_of_unit(other), None, "{other}");
        }
    }

    #[test]
    fn only_a_folder_of_its_own_under_srv_apps_is_wiped() {
        assert!(is_wipeable_app_dir("/srv/apps/shop"));
        assert!(is_wipeable_app_dir("/srv/apps/shop/"));
        for bad in ["/srv/apps", "/srv/apps/", "/srv/apps/../etc", "/srv/apps/shop/../..", "/srv/appsx/shop", "/etc", "", "/srv/apps//"] {
            assert!(!is_wipeable_app_dir(bad), "{bad:?} must not be wiped");
        }
    }

    #[test]
    fn source_dirs_that_would_reach_the_unit_file() {
        assert!(validate_source_dir("").is_ok());
        assert!(validate_source_dir("/srv/apps/shop").is_ok());
        for bad in ["srv/apps/shop", "/srv/apps/shop\nUser=root", "/srv/apps/../../etc", "/srv/apps/x\r"] {
            assert!(validate_source_dir(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_saved_build_only_goes_back_into_the_folder_it_came_from() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        built_app(&src, "good");
        let snap = ArtifactSnapshot::take_in(snaps.clone(), src.to_str().unwrap(), &task).await;

        std::fs::rename(&src, dir.path().join("away")).unwrap();
        built_app(&src, "someone else's");
        assert!(!snap.restore(&task).await.complete());
        assert_eq!(std::fs::read_to_string(src.join("node_modules/pkg/index.js")).unwrap(), "someone else's");
        assert!(snaps.join("node_modules").is_dir(), "the saved build is kept");
        task.finish(true);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkout_that_stays_on_the_new_commit_remembers_the_running_one() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let snaps = dir.path().join("snapshots/web");
        let source_dir = src.to_str().unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("old.txt"), "only in one").unwrap();
        let first = commit_app(&src, "one");
        built_app(&src, "good");
        let mut snap = ArtifactSnapshot::take_in(snaps, source_dir, &task).await;
        snap.hold_commit(app_git::head_commit(source_dir).await).await;
        std::fs::remove_file(src.join("old.txt")).unwrap();
        commit_app(&src, "two");
        std::fs::write(src.join("old.txt"), "written by hand").unwrap();

        assert_eq!(snap.restore(&task).await.checkout, app_git::Rollback::Stuck);
        let marker = dir.path().join("snapshots").join(RUNNING_COMMITS).join("web");
        assert_eq!(held_running_commit(&marker).await.as_deref(), Some(first.as_str()));
        task.finish(true);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_lockfile_the_repository_holds_is_installed_from() {
        let (_db, tasks) = tracker();
        let task = tasks.create("apps.update:web");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("web");
        let source_dir = src.to_str().unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join(LOCKFILE), "{}").unwrap();
        assert!(has_lockfile(source_dir).await, "a folder that is not a checkout keeps its lockfile");
        drop_own_lockfile(source_dir, &task).await;
        assert!(src.join(LOCKFILE).exists());

        std::fs::remove_file(src.join(LOCKFILE)).unwrap();
        commit_app(&src, "one");
        std::fs::write(src.join(LOCKFILE), "{}").unwrap();
        assert!(!has_lockfile(source_dir).await);
        drop_own_lockfile(source_dir, &task).await;
        assert!(!src.join(LOCKFILE).exists());

        std::fs::write(src.join(LOCKFILE), "{}").unwrap();
        commit_app(&src, "two");
        assert!(has_lockfile(source_dir).await);
        drop_own_lockfile(source_dir, &task).await;
        assert!(src.join(LOCKFILE).exists());
        task.finish(true);
    }

    #[test]
    fn an_app_may_use_every_port_up_to_the_last_one() {
        assert!(check_port(1024).is_ok());
        assert!(check_port(65535).is_ok());
        assert!(check_port(1023).is_err());
        assert!(check_port(10000).is_err());
    }

    #[tokio::test]
    async fn deleting_an_app_takes_only_its_own_saved_variables() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["shop.env.20261223T100000Z", "shop.env.abc", "shop-test.env.abc", "shop.env.a.b", "other.env.abc"];
        for file in files {
            std::fs::write(dir.path().join(file), "A=1\n").unwrap();
        }
        remove_env_backups(dir.path(), "shop").await;
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["other.env.abc", "shop-test.env.abc", "shop.env.a.b"]);
    }

    #[tokio::test]
    async fn a_folder_the_panel_does_not_remove_is_named() {
        let kept = wipe_app_dir("/home/someone/app").await.unwrap_err().to_string();
        assert!(kept.contains("/home/someone/app"), "{kept}");
    }

    #[tokio::test]
    async fn variables_that_cannot_be_read_are_never_shown_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_app_env(&dir.path().join("new.env")).await.unwrap(), "");
        assert!(read_app_env(dir.path()).await.is_err());
        std::fs::write(dir.path().join("bytes.env"), [b'A', b'=', 0xff]).unwrap();
        assert!(read_app_env(&dir.path().join("bytes.env")).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_plain_env_file_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("real"), "A=1\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join(".env.link")).unwrap();
        std::fs::write(dir.path().join(".env"), "A=1\n").unwrap();
        assert!(remove_env_file(&dir.path().join(".env.link")).await.is_err());
        assert!(matches!(remove_env_file(&dir.path().join(".env.none")).await, Err(AgentError::NotFound)));
        assert!(matches!(remove_env_file(&dir.path().join("sub/.env")).await, Err(AgentError::NotFound)));
        remove_env_file(&dir.path().join(".env")).await.unwrap();
        assert!(!dir.path().join(".env").exists());
        assert!(dir.path().join("real").exists());
    }

    #[test]
    fn a_refused_repository_url_is_shown_without_its_login() {
        let e = check_repo_url("https://me:hunter2@host/a b.git").unwrap_err().to_string();
        assert!(!e.contains("hunter2"), "{e}");
    }

    #[test]
    fn repository_urls_root_may_fetch() {
        for ok in [
            "https://github.com/owner/repo.git",
            "git@github.com:owner/repo.git",
            "git@my-alias:owner/repo.git",
            "ssh://git@gitlab.com:2222/owner/repo.git",
            "https://user@github.com:443/owner/repo.git",
        ] {
            assert!(check_repo_url(ok).is_ok(), "{ok} should be accepted");
        }
        for bad in [
            "",
            "/root/repo",
            "file:///root/repo",
            "ext::sh -c id",
            "git://host/repo",
            "my-alias@github.com:owner/repo.git",
            "file:///root/repo@x:",
            "ext::/srv/apps/x/run@x:y",
            "fd::3@x:y",
            "--upload-pack=/srv/apps/x/run@x:y",
            "-uX@x:y",
            "git@host:--upload-pack=x",
            "https://-oProxyCommand=x",
            "git@host:/path\\x",
        ] {
            assert!(check_repo_url(bad).is_err(), "{bad:?} should be refused");
        }
    }
}
