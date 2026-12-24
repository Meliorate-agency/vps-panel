use crate::error::{AgentError, AgentResult};
use crate::handlers::apps;
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

#[derive(Deserialize)]
pub struct ExecReq {
    pub cwd: String,
    pub command: String,
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub run_as: Option<String>,
    #[serde(default)]
    pub env_files: Vec<String>,
}

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 1800;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_ENV_BYTES: usize = 96 * 1024;
const ENV_VAR: &str = "VPS_PANEL_APP_ENV";
const PANEL_ENV_DIR: &str = "/etc/vps-panel/apps/";
const CODE_LOADING_NAMES: &[&str] = &[
    "PATH", "ENV", "SHELL", "SHELLOPTS", "IFS", "PS0", "PS1", "PS4", "PROMPT_COMMAND", "HOME", "CDPATH",
    "NODE_OPTIONS", "NODE_PATH", "RUBYOPT", "RUBYLIB", "PAGER", "MANPAGER", "EDITOR", "VISUAL", "LESSOPEN",
    "JAVA_TOOL_OPTIONS",
];
const CODE_LOADING_PREFIXES: &[&str] = &["LD_", "BASH_", "GIT_", "PYTHON", "PERL"];

enum Frame {
    Out(String),
    Err(String),
    Exit(i32),
    Notice(String),
}

impl Frame {
    fn encode(&self) -> String {
        let v = match self {
            Frame::Out(d) => json!({ "t": "out", "d": d }),
            Frame::Err(d) => json!({ "t": "err", "d": d }),
            Frame::Exit(code) => json!({ "t": "exit", "code": code }),
            Frame::Notice(d) => json!({ "t": "notice", "d": d }),
        };
        format!("{v}\n")
    }
}

struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    fn kill(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_group(pid);
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;
    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn is_valid_username(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(unix)]
fn home_of(user: &str) -> AgentResult<String> {
    let entry = nix::unistd::User::from_name(user)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwnam: {e}")))?
        .ok_or_else(|| AgentError::Invalid(format!("no such user: {user}")))?;
    Ok(apps::home_for(&entry.dir.to_string_lossy()))
}

#[cfg(not(unix))]
fn home_of(_user: &str) -> AgentResult<String> {
    Ok("/root".to_string())
}

fn build_script(command: &str, run_as: Option<(&str, &str)>) -> String {
    let load = format!("eval \"${ENV_VAR}\"; unset {ENV_VAR}");
    match run_as {
        None => format!("{load}\n{command}"),
        Some((user, home)) => format!(
            "exec runuser -u {} -p -- env HOME={} bash -lc {}\n",
            shell_quote(user),
            shell_quote(home),
            shell_quote(&format!("{load}; umask 022; {command}")),
        ),
    }
}

#[derive(Default)]
struct LoadedEnv {
    exports: String,
    loaded: Vec<String>,
    skipped: Vec<String>,
}

fn panel_env_app(file: &str) -> Option<&str> {
    file.strip_prefix(PANEL_ENV_DIR)?
        .strip_suffix(".env")
        .filter(|name| crate::validate::validate_name(name).is_ok())
}

fn loads_code(key: &str) -> bool {
    CODE_LOADING_NAMES.contains(&key) || CODE_LOADING_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn add_env_file(env: &mut LoadedEnv, file: &str, body: &str, docker: Option<bool>, as_root: bool) {
    let pairs = match docker {
        Some(docker) => apps::parse_app_env(body, docker),
        None => apps::parse_unit_env_file(&plain_dotenv(body)),
    };
    let mut exports = String::new();
    for kv in pairs {
        if (docker.is_none() || as_root) && loads_code(&kv.key) {
            continue;
        }
        exports.push_str(&format!("export {}={}\n", kv.key, shell_quote(&kv.value.replace('\0', ""))));
    }
    if env.exports.len() + exports.len() > MAX_ENV_BYTES {
        env.skipped.push(format!("{file} (too large)"));
        return;
    }
    env.exports.push_str(&exports);
    env.loaded.push(file.to_string());
}

fn plain_dotenv(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for line in body.lines() {
        let own = line.trim_start().strip_prefix("export ").map_or(line, str::trim_start);
        let unquoted = own
            .split_once('=')
            .filter(|(key, value)| apps::is_valid_env_key(key.trim()) && !value.trim_start().starts_with(['"', '\'']))
            .and_then(|(_, value)| value.find(" #").map(|at| own.len() - value.len() + at));
        out.push_str(unquoted.map_or(own, |at| &own[..at]));
        out.push('\n');
    }
    out
}

fn load_env_files(files: &[String], as_root: bool) -> LoadedEnv {
    let mut env = LoadedEnv::default();
    for file in files {
        let path = std::path::Path::new(file);
        if !path.is_file() {
            continue;
        }
        let app = panel_env_app(file);
        if as_root && app.is_none() {
            env.skipped.push(format!("{file} (an app can write it, so it is not used as root)"));
            continue;
        }
        match apps::read_plain_file(path, MAX_ENV_BYTES as u64) {
            Some(body) => {
                let docker = app.map(super::docker_apps::is_docker_app);
                add_env_file(&mut env, file, &String::from_utf8_lossy(&body), docker, as_root);
            }
            None => env.skipped.push(format!("{file} (it cannot be read)")),
        }
    }
    env
}

pub async fn exec(axum::Json(req): axum::Json<ExecReq>) -> AgentResult<Response> {
    if req.command.trim().is_empty() {
        return Err(AgentError::Invalid("command must not be empty".into()));
    }

    let cwd = tokio::fs::canonicalize(&req.cwd)
        .await
        .map_err(|_| AgentError::Invalid(format!("{} does not exist", req.cwd)))?;
    let meta = tokio::fs::metadata(&cwd).await.map_err(AgentError::Io)?;
    if !meta.is_dir() {
        return Err(AgentError::Invalid(format!(
            "{} is not a directory",
            cwd.display()
        )));
    }

    let timeout = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS);

    let run_as = match req.run_as.as_deref() {
        None | Some("") | Some("root") => None,
        Some(user) => {
            if !is_valid_username(user) {
                return Err(AgentError::Invalid(format!("invalid user name: {user}")));
            }
            Some((user.to_string(), home_of(user)?))
        }
    };

    let env = load_env_files(&req.env_files, run_as.is_none());

    let mut preamble: Vec<Frame> = Vec::new();
    if let Some((user, _)) = &run_as {
        preamble.push(Frame::Notice(format!("running as {user}")));
    }
    if !env.loaded.is_empty() {
        preamble.push(Frame::Notice(format!("loaded env: {}", env.loaded.join(", "))));
    }
    if !env.skipped.is_empty() {
        preamble.push(Frame::Notice(format!("env not loaded: {}", env.skipped.join(", "))));
    }

    let script = build_script(
        &req.command,
        run_as.as_ref().map(|(u, h)| (u.as_str(), h.as_str())),
    );

    let mut cmd = Command::new("bash");
    cmd.arg("-lc")
        .arg(&script)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", "/root")
        .env("USER", "root")
        .env("TERM", "dumb")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env(ENV_VAR, &env.exports)
        .kill_on_drop(true);
    if run_as.is_some() {
        for name in crate::exec::AGENT_SECRET_ENV {
            cmd.env_remove(name);
        }
    }

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(AgentError::Io)?;
    let group = ProcessGroup(child.id());
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let (tx, mut rx) = mpsc::channel::<Frame>(256);

    let out_tx = tx.clone();
    tokio::spawn(async move {
        let a = tokio::spawn(pump(stdout, out_tx.clone(), false));
        let b = tokio::spawn(pump(stderr, out_tx.clone(), true));
        let _ = a.await;
        let _ = b.await;
        let code = child
            .wait()
            .await
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(-1);
        let _ = out_tx.send(Frame::Exit(code)).await;
    });
    drop(tx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    let stream = async_stream::stream! {
        let mut group = group;
        for frame in preamble {
            yield Ok::<Vec<u8>, std::io::Error>(frame.encode().into_bytes());
        }
        let mut lines = 0usize;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(frame)) => {
                    let done = matches!(frame, Frame::Exit(_));
                    yield Ok::<Vec<u8>, std::io::Error>(frame.encode().into_bytes());
                    if done {
                        break;
                    }
                    lines += 1;
                    if lines >= MAX_LINES {
                        group.kill();
                        yield Ok(Frame::Notice(format!(
                            "stopped after {MAX_LINES} lines of output — process killed"
                        ))
                        .encode()
                        .into_bytes());
                        yield Ok(Frame::Exit(-1).encode().into_bytes());
                        break;
                    }
                }
                Ok(None) => {
                    yield Ok(Frame::Exit(-1).encode().into_bytes());
                    break;
                }
                Err(_) => {
                    group.kill();
                    yield Ok(Frame::Notice(format!(
                        "timed out after {timeout}s — process killed"
                    ))
                    .encode()
                    .into_bytes());
                    yield Ok(Frame::Exit(-1).encode().into_bytes());
                    break;
                }
            }
        }
    };

    Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("X-Accel-Buffering", "no")
        .body(axum::body::Body::from_stream(stream))
        .map_err(|e| AgentError::Other(anyhow::anyhow!("build exec response: {e}")))
}

async fn pump<R>(reader: R, tx: mpsc::Sender<Frame>, is_err: bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut line: Vec<u8> = Vec::with_capacity(1024);

    let emit = |buf: &mut Vec<u8>, truncated: bool| {
        let mut text = String::from_utf8_lossy(buf).into_owned();
        if text.ends_with('\r') {
            text.pop();
        }
        if truncated {
            text.push_str(" …[line truncated]");
        }
        buf.clear();
        if is_err {
            Frame::Err(text)
        } else {
            Frame::Out(text)
        }
    };

    loop {
        let (complete, consumed) = {
            let buf = match reader.fill_buf().await {
                Ok(b) => b,
                Err(_) => break,
            };
            if buf.is_empty() {
                break;
            }
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    line.extend_from_slice(&buf[..i]);
                    (true, i + 1)
                }
                None => {
                    let room = MAX_LINE_BYTES.saturating_sub(line.len()).max(1);
                    let take = buf.len().min(room);
                    line.extend_from_slice(&buf[..take]);
                    (false, take)
                }
            }
        };
        reader.consume(consumed);

        if complete {
            if tx.send(emit(&mut line, false)).await.is_err() {
                return;
            }
        } else if line.len() >= MAX_LINE_BYTES && tx.send(emit(&mut line, true)).await.is_err() {
            return;
        }
    }

    if !line.is_empty() {
        let _ = tx.send(emit(&mut line, false)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_one_json_object_per_line() {
        let out = Frame::Out("hello".into()).encode();
        assert!(out.ends_with('\n'));
        assert_eq!(out.matches('\n').count(), 1);
        assert_eq!(out.trim(), r#"{"d":"hello","t":"out"}"#);
        assert_eq!(Frame::Exit(0).encode().trim(), r#"{"code":0,"t":"exit"}"#);
    }

    #[test]
    fn frame_payloads_are_json_escaped() {
        let sneaky = Frame::Out("a\"b\nc".into()).encode();
        assert_eq!(sneaky.matches('\n').count(), 1);
        assert!(sneaky.contains(r#"a\"b\nc"#));
    }

    fn run_with(exports: &str, command: &str) -> String {
        let out = std::process::Command::new("bash")
            .args(["-c", &build_script(command, None)])
            .env(ENV_VAR, exports)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn env_files_are_read_as_data_before_the_command_owner_2026_12_23() {
        let mut env = LoadedEnv::default();
        let body = "A=$(echo ran)\nB='it'\\''s'\nC=\"two\nlines\"\n";
        add_env_file(&mut env, "/etc/vps-panel/apps/x.env", body, Some(false), true);
        assert_eq!(env.loaded, ["/etc/vps-panel/apps/x.env"]);
        let shown = run_with(&env.exports, "printf '%s|%s' \"$A\" \"$C\"; echo \"|${VPS_PANEL_APP_ENV-unset}\"");
        assert_eq!(shown, "$(echo ran)|two\nlines|unset\n");
        assert!(run_with("", "echo fine").contains("fine"));
    }

    #[test]
    fn run_as_drops_privileges_before_the_env_is_loaded_owner_2026_12_23() {
        let s = build_script("npm run db:migrate", Some(("apps", "/srv/apps")));
        assert!(s.starts_with("exec runuser -u 'apps' -p -- env HOME='/srv/apps' bash -lc '"));
        assert!(s.find("runuser").unwrap() < s.find("eval").unwrap());
        assert!(s.contains("umask 022; npm run db:migrate"));
    }

    #[test]
    fn a_project_env_file_gives_values_and_never_loads_code() {
        let mut env = LoadedEnv::default();
        let body = "export A=1\nB=two # note\nC=\"x # y\"\nLD_PRELOAD=/tmp/x.so\nPATH=/tmp\nNODE_OPTIONS=-r x\nURL=http://a/#b\n";
        add_env_file(&mut env, "/srv/apps/x/.env", body, None, false);
        assert_eq!(env.exports, "export A='1'\nexport B='two'\nexport C='x # y'\nexport URL='http://a/#b'\n");

        let mut own = LoadedEnv::default();
        add_env_file(&mut own, "/etc/vps-panel/apps/x.env", "NODE_OPTIONS=--max-old-space-size=512\n", Some(false), false);
        assert_eq!(own.exports, "export NODE_OPTIONS='--max-old-space-size=512'\n");
    }

    #[test]
    fn as_root_only_the_panel_s_own_env_files_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join(".env");
        std::fs::write(&project, "A=1\n").unwrap();
        let files = [project.display().to_string(), "/nowhere/.env".to_string()];
        let as_root = load_env_files(&files, true);
        assert!(as_root.exports.is_empty());
        assert_eq!((as_root.loaded.len(), as_root.skipped.len()), (0, 1));
        assert_eq!(load_env_files(&files, false).exports, "export A='1'\n");
        assert_eq!(panel_env_app("/etc/vps-panel/apps/shop.env"), Some("shop"));
        assert_eq!(panel_env_app("/etc/vps-panel/apps/../../x.env"), None);
    }

    #[test]
    fn shell_metacharacters_in_commands_and_users_are_quoted() {
        let s = build_script("echo 'a'", Some(("a'b; rm -rf /", "/tmp")));
        assert!(s.contains(r"'a'\''b; rm -rf /'"));
        assert!(s.contains(r"echo '\''a"));
    }

    #[test]
    fn usernames_are_validated_against_linux_naming() {
        assert!(is_valid_username("apps"));
        assert!(is_valid_username("_svc"));
        assert!(is_valid_username("deploy-bot"));
        assert!(!is_valid_username(""));
        assert!(!is_valid_username("Root"));
        assert!(!is_valid_username("app;rm -rf /"));
        assert!(!is_valid_username("../root"));
    }

    #[test]
    fn timeout_is_clamped_to_a_sane_window() {
        let clamp = |v: u64| v.clamp(1, MAX_TIMEOUT_SECS);
        assert_eq!(clamp(0), 1);
        assert_eq!(clamp(60), 60);
        assert_eq!(clamp(u64::MAX), MAX_TIMEOUT_SECS);
    }
}
