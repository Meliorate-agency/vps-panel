use crate::error::{AgentError, AgentResult};
use crate::fs_atomic;
use crate::handlers::apps::{
    is_valid_env_key, parse_app_env, parse_env_file, parse_unit_env_file, render_app_env, systemd_env_quote,
};
use crate::handlers::docker_apps;
use crate::state::AppState;
use crate::validate::validate_name;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};
use tokio::sync::{Mutex, MutexGuard};

pub const AGENT_ENV_PREFIX: &str = "BY_AGENT_";
const MAX_KEY_LEN: usize = 128;
const MAX_VALUE_LEN: usize = 8192;
const KEEP_BACKUPS: usize = 20;
const APPS_ENV_DIR: &str = "/etc/vps-panel/apps";

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

pub(crate) async fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().await
}

#[derive(Deserialize)]
pub struct AppendEnv {
    pub key: String,
    pub value: String,
}

#[derive(Serialize, Debug)]
pub struct AppendEnvResp {
    pub ok: bool,
    pub key: String,
    pub restarted: bool,
    pub backup: String,
}

pub fn validate_agent_key(key: &str) -> AgentResult<()> {
    let rest = key.strip_prefix(AGENT_ENV_PREFIX).unwrap_or("");
    let ok = key.len() <= MAX_KEY_LEN
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && is_valid_env_key(key);
    if ok {
        Ok(())
    } else {
        Err(AgentError::Invalid(format!(
            "invalid name: it must start with {AGENT_ENV_PREFIX}, then use only A-Z, 0-9 and _ (at most {MAX_KEY_LEN} characters)"
        )))
    }
}

const PROTECTED_NAMES: &[&str] = &[
    "PORT",
    "PATH",
    "HOME",
    "SHELL",
    "ENV",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "SHELLOPTS",
    "BASHOPTS",
    "IFS",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
];

pub fn validate_replace_key(key: &str) -> AgentResult<()> {
    if key.len() > MAX_KEY_LEN || !is_valid_env_key(key) {
        return Err(AgentError::Invalid(format!(
            "invalid name: use the exact variable name (letters, digits and _, at most {MAX_KEY_LEN} characters)"
        )));
    }
    let upper = key.to_ascii_uppercase();
    if PROTECTED_NAMES.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
    {
        return Err(AgentError::Invalid(format!(
            "{key} is protected: it controls how programs start and cannot be changed over MCP"
        )));
    }
    Ok(())
}

pub fn validate_agent_value(value: &str) -> AgentResult<()> {
    if value.len() > MAX_VALUE_LEN {
        return Err(AgentError::Invalid(format!(
            "value is too long (at most {MAX_VALUE_LEN} bytes)"
        )));
    }
    if value.contains(['\n', '\r', '\0']) {
        return Err(AgentError::Invalid(
            "value must not contain line breaks or null bytes".into(),
        ));
    }
    Ok(())
}

fn render_line(key: &str, value: &str, docker: bool) -> String {
    if docker {
        format!("{key}={value}\n")
    } else {
        format!("{key}={}\n", systemd_env_quote(value))
    }
}

fn key_exists(body: &str, key: &str, docker: bool) -> bool {
    let entries = if docker {
        parse_env_file(body)
    } else {
        parse_unit_env_file(body)
    };
    entries.iter().any(|e| e.key == key)
        || body.lines().any(|l| {
            let l = l.trim_start();
            l.strip_prefix(key)
                .is_some_and(|r| r.trim_start().starts_with('='))
        })
}

pub async fn append_at(
    dir: &FsPath,
    name: &str,
    key: &str,
    value: &str,
    docker: bool,
    gid: u32,
    stamp: &str,
) -> AgentResult<AppendEnvResp> {
    validate_name(name)?;
    validate_agent_key(key)?;
    validate_agent_value(value)?;
    let _guard = env_lock().await;
    let env_path = dir.join(format!("{name}.env"));
    let body = read_env(&env_path, name).await?;
    if key_exists(&body, key, docker) {
        return Err(AgentError::Conflict(format!(
            "{key} already exists; apps.add_env never changes an existing variable (use apps.replace_env with its exact name)"
        )));
    }

    let mut next = body.clone();
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&render_line(key, value, docker));
    let backup = backup_then_write(dir, name, &env_path, &body, &next, gid, stamp).await?;
    Ok(AppendEnvResp {
        ok: true,
        key: key.to_string(),
        restarted: false,
        backup,
    })
}

pub async fn replace_at(
    dir: &FsPath,
    name: &str,
    key: &str,
    value: &str,
    docker: bool,
    gid: u32,
    stamp: &str,
) -> AgentResult<AppendEnvResp> {
    validate_name(name)?;
    validate_replace_key(key)?;
    validate_agent_value(value)?;
    let _guard = env_lock().await;
    let env_path = dir.join(format!("{name}.env"));
    let body = read_env(&env_path, name).await?;
    let mut entries = parse_app_env(&body, docker);
    let mut found = false;
    for e in entries.iter_mut().filter(|e| e.key == key) {
        e.value = value.to_string();
        found = true;
    }
    if !found {
        return Err(AgentError::Invalid(format!(
            "{key} does not exist in app {name:?}: give the exact name of an existing variable (new ones go through apps.add_env)"
        )));
    }
    let next = render_app_env(&entries, docker);
    let backup = backup_then_write(dir, name, &env_path, &body, &next, gid, stamp).await?;
    Ok(AppendEnvResp {
        ok: true,
        key: key.to_string(),
        restarted: false,
        backup,
    })
}

#[derive(Serialize, Debug)]
pub struct EnvNamesResp {
    pub names: Vec<String>,
}

pub async fn names_at(dir: &FsPath, name: &str, docker: bool) -> AgentResult<EnvNamesResp> {
    validate_name(name)?;
    let body = read_env(&dir.join(format!("{name}.env")), name).await?;
    let mut names: Vec<String> = parse_app_env(&body, docker).into_iter().map(|e| e.key).collect();
    names.sort();
    names.dedup();
    Ok(EnvNamesResp { names })
}

async fn read_env(env_path: &FsPath, name: &str) -> AgentResult<String> {
    match tokio::fs::read_to_string(env_path).await {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AgentError::Invalid(format!(
            "app {name:?} has no env file yet: deploy it first"
        ))),
        Err(e) => Err(AgentError::Io(e)),
    }
}

async fn backup_then_write(
    dir: &FsPath,
    name: &str,
    env_path: &FsPath,
    old: &str,
    next: &str,
    gid: u32,
    stamp: &str,
) -> AgentResult<String> {
    let backup_dir = dir.join("env-backups");
    fs_atomic::ensure_dir(&backup_dir, 0o700).await?;
    let backup = backup_dir.join(format!("{name}.env.{stamp}"));
    fs_atomic::write(&backup, old.as_bytes(), 0o600).await?;
    prune_backups(&backup_dir, name).await;
    fs_atomic::write(env_path, next.as_bytes(), 0o640).await?;
    if gid != 0 {
        let _ = fs_atomic::chown_blocking(env_path, 0, gid);
    }
    Ok(backup.display().to_string())
}

async fn prune_backups(dir: &FsPath, name: &str) {
    let prefix = format!("{name}.env.");
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let mut found: Vec<String> = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        let f = e.file_name().to_string_lossy().into_owned();
        if f.strip_prefix(&prefix)
            .is_some_and(|s| s.chars().all(|c| c.is_ascii_alphanumeric()))
        {
            found.push(f);
        }
    }
    found.sort();
    let extra = found.len().saturating_sub(KEEP_BACKUPS);
    for f in found.into_iter().take(extra) {
        let _ = tokio::fs::remove_file(dir.join(f)).await;
    }
}

pub async fn append_env(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<AppendEnv>,
) -> AgentResult<Json<AppendEnvResp>> {
    validate_name(&name)?;
    let resp = append_at(
        &PathBuf::from(APPS_ENV_DIR),
        &name,
        &req.key,
        &req.value,
        docker_apps::is_docker_app(&name),
        state.config.apps_gid,
        &now_stamp(),
    )
    .await?;
    tracing::info!(app = %name, key = %resp.key, "agent env variable appended");
    Ok(Json(resp))
}

pub async fn replace_env(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<AppendEnv>,
) -> AgentResult<Json<AppendEnvResp>> {
    validate_name(&name)?;
    let resp = replace_at(
        &PathBuf::from(APPS_ENV_DIR),
        &name,
        &req.key,
        &req.value,
        docker_apps::is_docker_app(&name),
        state.config.apps_gid,
        &now_stamp(),
    )
    .await?;
    tracing::info!(app = %name, key = %resp.key, "agent env variable replaced");
    Ok(Json(resp))
}

pub async fn env_names(Path(name): Path<String>) -> AgentResult<Json<EnvNamesResp>> {
    validate_name(&name)?;
    Ok(Json(
        names_at(&PathBuf::from(APPS_ENV_DIR), &name, docker_apps::is_docker_app(&name)).await?,
    ))
}

fn now_stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("agent-env-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_must_carry_the_prefix_and_be_upper_case() {
        assert!(validate_agent_key("BY_AGENT_API_KEY").is_ok());
        assert!(validate_agent_key("BY_AGENT_X1").is_ok());
        for bad in [
            "BY_AGENT_",
            "API_KEY",
            "by_agent_x",
            "BY_AGENT_lower",
            "BY_AGENT_A-B",
            "BY_AGENT_A B",
            "BY_AGENT_A=B",
            "NODE_OPTIONS",
            "XBY_AGENT_A",
            "BY_AGENT_Ä",
        ] {
            assert!(validate_agent_key(bad).is_err(), "{bad} should be refused");
        }
        assert!(validate_agent_key(&format!("BY_AGENT_{}", "A".repeat(200))).is_err());
    }

    #[test]
    fn values_with_line_breaks_or_nulls_are_refused() {
        assert!(validate_agent_value("plain value with spaces = and \"quotes\" $HOME").is_ok());
        for bad in ["a\nB=1", "a\rb", "a\0b"] {
            assert!(validate_agent_value(bad).is_err());
        }
        assert!(validate_agent_value(&"x".repeat(MAX_VALUE_LEN + 1)).is_err());
    }

    #[tokio::test]
    async fn appends_a_new_name_and_keeps_a_backup() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "PORT=3000\nSECRET=\"s3cr3t\"").unwrap();
        let r = append_at(&d, "web", "BY_AGENT_TOKEN", "a \"b\" $c", false, 0, "20261212T000000000Z")
            .await
            .unwrap();
        assert!(r.ok && !r.restarted);
        let body = std::fs::read_to_string(d.join("web.env")).unwrap();
        assert!(body.starts_with("PORT=3000\nSECRET=\"s3cr3t\"\n"));
        let parsed = parse_unit_env_file(&body);
        let got = parsed.iter().find(|e| e.key == "BY_AGENT_TOKEN").unwrap();
        assert_eq!(got.value, "a \"b\" $c");
        assert_eq!(parsed.len(), 3);
        let backup = std::fs::read_to_string(d.join("env-backups/web.env.20261212T000000000Z")).unwrap();
        assert_eq!(backup, "PORT=3000\nSECRET=\"s3cr3t\"");
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn never_overwrites_an_existing_name_and_does_not_echo_its_value() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "BY_AGENT_TOKEN=old-secret\n").unwrap();
        let e = append_at(&d, "web", "BY_AGENT_TOKEN", "new", false, 0, "1")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("already exists"));
        assert!(!e.contains("old-secret") && !e.contains("new"));
        assert_eq!(std::fs::read_to_string(d.join("web.env")).unwrap(), "BY_AGENT_TOKEN=old-secret\n");
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn a_name_hidden_after_spaces_still_counts_as_existing() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "  BY_AGENT_A = 1\n").unwrap();
        assert!(append_at(&d, "web", "BY_AGENT_A", "2", false, 0, "1").await.is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn docker_apps_get_a_plain_line() {
        let d = tmp();
        std::fs::write(d.join("box.env"), "A=1\n").unwrap();
        append_at(&d, "box", "BY_AGENT_URL", "https://x/?a=1&b=\"2\"", true, 0, "1")
            .await
            .unwrap();
        let body = std::fs::read_to_string(d.join("box.env")).unwrap();
        assert_eq!(body, "A=1\nBY_AGENT_URL=https://x/?a=1&b=\"2\"\n");
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn an_app_without_an_env_file_is_refused_and_nothing_is_created() {
        let d = tmp();
        assert!(append_at(&d, "ghost", "BY_AGENT_A", "1", false, 0, "1").await.is_err());
        assert!(!d.join("ghost.env").exists());
        assert!(append_at(&d, "../etc", "BY_AGENT_A", "1", false, 0, "1").await.is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn keeps_only_the_newest_backups() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "").unwrap();
        for i in 0..(KEEP_BACKUPS + 3) {
            append_at(&d, "web", &format!("BY_AGENT_K{i}"), "v", false, 0, &format!("{i:04}"))
                .await
                .unwrap();
        }
        let n = std::fs::read_dir(d.join("env-backups")).unwrap().count();
        assert_eq!(n, KEEP_BACKUPS);
        assert!(!d.join("env-backups/web.env.0000").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn replacing_needs_a_real_name_and_never_a_startup_variable() {
        assert!(validate_replace_key("DATABASE_URL").is_ok());
        assert!(validate_replace_key("next_auth_secret").is_ok());
        assert!(validate_replace_key("BY_AGENT_X").is_ok());
        for bad in [
            "NODE_OPTIONS", "node_options", "LD_PRELOAD", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES",
            "PATH", "PORT", "BASH_ENV", "PYTHONPATH", "A-B", "A=B", "", "1ABC",
        ] {
            assert!(validate_replace_key(bad).is_err(), "{bad} should be refused");
        }
    }

    #[tokio::test]
    async fn replaces_an_existing_value_and_keeps_the_rest() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "PORT=3000\nDATABASE_URL=\"postgres://old\"\nAPI=1\n").unwrap();
        let r = replace_at(&d, "web", "DATABASE_URL", "postgres://new \"x\" $y", false, 0, "1")
            .await
            .unwrap();
        assert!(r.ok && !r.restarted);
        let parsed = parse_unit_env_file(&std::fs::read_to_string(d.join("web.env")).unwrap());
        let v: Vec<(&str, &str)> = parsed.iter().map(|e| (e.key.as_str(), e.value.as_str())).collect();
        assert_eq!(v, vec![("PORT", "3000"), ("DATABASE_URL", "postgres://new \"x\" $y"), ("API", "1")]);
        assert_eq!(
            std::fs::read_to_string(d.join("env-backups/web.env.1")).unwrap(),
            "PORT=3000\nDATABASE_URL=\"postgres://old\"\nAPI=1\n"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn replacing_a_missing_name_creates_nothing_and_echoes_no_value() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "DATABASE_URL=old-secret\n").unwrap();
        let e = replace_at(&d, "web", "DATABASE_URI", "zzz-new", false, 0, "1")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not exist"));
        assert!(!e.contains("old-secret") && !e.contains("zzz-new"));
        assert_eq!(std::fs::read_to_string(d.join("web.env")).unwrap(), "DATABASE_URL=old-secret\n");
        assert!(!d.join("env-backups").exists());
        let e = replace_at(&d, "web", "DATABASE_URL", "a\nNODE_OPTIONS=x", false, 0, "1").await;
        assert!(e.is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn replacing_in_a_docker_app_writes_docker_lines() {
        let d = tmp();
        std::fs::write(d.join("box.env"), "A=1\nB=2\n").unwrap();
        replace_at(&d, "box", "B", "x=\"y\"", true, 0, "1").await.unwrap();
        assert_eq!(std::fs::read_to_string(d.join("box.env")).unwrap(), "A=1\nB=x=\"y\"\n");
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn names_come_back_sorted_without_values() {
        let d = tmp();
        std::fs::write(d.join("web.env"), "ZED=secret-z\n# COMMENTED=x\nAPI_KEY=\"secret-a\"\nZED=again\nB=\n").unwrap();
        let r = names_at(&d, "web", false).await.unwrap();
        assert_eq!(r.names, vec!["API_KEY", "B", "ZED"]);
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("secret"));
        assert!(names_at(&d, "ghost", false).await.is_err());
        let _ = std::fs::remove_dir_all(d);
    }
}
