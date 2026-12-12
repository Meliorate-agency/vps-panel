use crate::error::{AgentError, AgentResult};
use crate::fs_atomic;
use crate::handlers::apps::{is_valid_env_key, parse_env_file, parse_unit_env_file, systemd_env_quote};
use crate::handlers::docker_apps;
use crate::state::AppState;
use crate::validate::validate_name;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};
use tokio::sync::Mutex;

pub const AGENT_ENV_PREFIX: &str = "BY_AGENT_";
const MAX_KEY_LEN: usize = 128;
const MAX_VALUE_LEN: usize = 8192;
const KEEP_BACKUPS: usize = 20;
const APPS_ENV_DIR: &str = "/etc/vps-panel/apps";

static APPEND_LOCK: Mutex<()> = Mutex::const_new(());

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
    let _guard = APPEND_LOCK.lock().await;
    let env_path = dir.join(format!("{name}.env"));
    let body = match tokio::fs::read_to_string(&env_path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AgentError::Invalid(format!(
                "app {name:?} has no env file yet: deploy it first"
            )))
        }
        Err(e) => return Err(AgentError::Io(e)),
    };
    if key_exists(&body, key, docker) {
        return Err(AgentError::Conflict(format!(
            "{key} already exists; existing variables are never changed"
        )));
    }

    let backup_dir = dir.join("env-backups");
    fs_atomic::ensure_dir(&backup_dir, 0o700).await?;
    let backup = backup_dir.join(format!("{name}.env.{stamp}"));
    fs_atomic::write(&backup, body.as_bytes(), 0o600).await?;
    prune_backups(&backup_dir, name).await;

    let mut next = body;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&render_line(key, value, docker));
    fs_atomic::write(&env_path, next.as_bytes(), 0o640).await?;
    if gid != 0 {
        let _ = fs_atomic::chown_blocking(&env_path, 0, gid);
    }
    Ok(AppendEnvResp {
        ok: true,
        key: key.to_string(),
        restarted: false,
        backup: backup.display().to_string(),
    })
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
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
    let resp = append_at(
        &PathBuf::from(APPS_ENV_DIR),
        &name,
        &req.key,
        &req.value,
        docker_apps::is_docker_app(&name),
        state.config.apps_gid,
        &stamp,
    )
    .await?;
    tracing::info!(app = %name, key = %resp.key, "agent env variable appended");
    Ok(Json(resp))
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
}
