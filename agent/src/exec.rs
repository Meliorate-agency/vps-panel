use crate::error::{AgentError, AgentResult};
use std::ffi::OsStr;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

#[derive(Debug, Default)]
pub struct ExecOutput {
    pub stdout: String,
}

const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);

const GIT_ENV: [(&str, &str); 4] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_HTTP_LOW_SPEED_LIMIT", "1000"),
    ("GIT_HTTP_LOW_SPEED_TIME", "60"),
    (
        "GIT_SSH_COMMAND",
        "ssh -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=4",
    ),
];

pub const AGENT_SECRET_ENV: [&str; 4] = [
    "AGENT_TOKEN",
    "JWT_SECRET",
    "ADMIN_INITIAL_PASSWORD",
    "RESTIC_PASSWORD",
];

fn command<S, I>(cmd: &str, args: I) -> Command
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
{
    let mut command = Command::new(cmd);
    command.args(args);
    for name in AGENT_SECRET_ENV {
        command.env_remove(name);
    }
    if cmd == "git" {
        command.envs(GIT_ENV);
    }
    command.kill_on_drop(true);
    command
}

pub async fn run<S, I>(cmd: &str, args: I) -> AgentResult<ExecOutput>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
{
    run_envs(cmd, args, Vec::<(&str, String)>::new()).await
}

pub async fn run_envs<S, I, E, K, V>(cmd: &str, args: I, envs: E) -> AgentResult<ExecOutput>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    E: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut command = command(cmd, args);
    for (k, v) in envs {
        command.env(k, v);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(AgentError::Io)?;
    collect(cmd, child).await
}

pub async fn run_with_input<S, I>(cmd: &str, args: I, stdin_data: &str) -> AgentResult<ExecOutput>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
{
    let mut child = command(cmd, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(AgentError::Io)?;

    let stdin = child.stdin.take();
    let write = async move {
        use tokio::io::AsyncWriteExt;
        if let Some(mut stdin) = stdin {
            stdin.write_all(stdin_data.as_bytes()).await?;
            stdin.shutdown().await?;
        }
        Ok::<(), std::io::Error>(())
    };
    tokio::pin!(write);
    let collected = collect(cmd, child);
    tokio::pin!(collected);
    let mut written: Option<std::io::Result<()>> = None;
    let out = loop {
        tokio::select! {
            biased;
            r = &mut write, if written.is_none() => written = Some(r),
            out = &mut collected => break out,
        }
    };
    let out = out?;
    match written {
        Some(Ok(())) => Ok(out),
        Some(Err(e)) => Err(AgentError::Io(e)),
        None => Err(AgentError::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            format!("{cmd} exited before it had read all of its input"),
        ))),
    }
}

async fn collect(cmd: &str, mut child: Child) -> AgentResult<ExecOutput> {
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let status = {
        let reads = async {
            let (a, b) = tokio::join!(read_all(&mut out, &mut out_buf), read_all(&mut err, &mut err_buf));
            a.and(b)
        };
        tokio::pin!(reads);
        tokio::select! {
            r = &mut reads => {
                r.map_err(AgentError::Io)?;
                child.wait().await.map_err(AgentError::Io)?
            }
            s = child.wait() => {
                let s = s.map_err(AgentError::Io)?;
                let _ = tokio::time::timeout(DRAIN_AFTER_EXIT, &mut reads).await;
                s
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out_buf).to_string();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&err_buf).to_string();
        return Err(AgentError::Subprocess {
            cmd: cmd.to_string(),
            code: status.code().unwrap_or(-1),
            stderr,
        });
    }
    Ok(ExecOutput { stdout })
}

async fn read_all<R: AsyncRead + Unpin>(r: &mut R, buf: &mut Vec<u8>) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

pub async fn run_streaming<S, I, F>(cmd: &str, args: I, on_line: F) -> AgentResult<i32>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    F: FnMut(&str) + Send,
{
    run_streaming_envs(cmd, args, Vec::<(&str, &str)>::new(), on_line).await
}

pub async fn run_streaming_envs<S, I, E, K, V, F>(
    cmd: &str,
    args: I,
    envs: E,
    mut on_line: F,
) -> AgentResult<i32>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    E: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
    F: FnMut(&str) + Send,
{
    let mut command = command(cmd, args);
    for (k, v) in envs {
        command.env(k, v);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(AgentError::Io)?;
    let status = stream_child(&mut child, &mut on_line).await?;
    Ok(status.code().unwrap_or(-1))
}

async fn stream_child<F>(child: &mut Child, on_line: &mut F) -> AgentResult<ExitStatus>
where
    F: FnMut(&str) + Send,
{
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let mut out_reader = BufReader::new(stdout);
    let mut err_reader = BufReader::new(stderr);
    let mut out_buf: Vec<u8> = Vec::new();
    let mut err_buf: Vec<u8> = Vec::new();

    let mut out_done = false;
    let mut err_done = false;
    let mut exit: Option<ExitStatus> = None;
    let mut drain_until: Option<tokio::time::Instant> = None;
    while !(out_done && err_done) {
        let deadline = drain_until.unwrap_or_else(tokio::time::Instant::now);
        tokio::select! {
            n = out_reader.read_until(b'\n', &mut out_buf), if !out_done => match n {
                Ok(0) => out_done = true,
                Ok(_) => on_line(&take_line(&mut out_buf)),
                Err(e) => return Err(AgentError::Io(e)),
            },
            n = err_reader.read_until(b'\n', &mut err_buf), if !err_done => match n {
                Ok(0) => err_done = true,
                Ok(_) => on_line(&take_line(&mut err_buf)),
                Err(e) => return Err(AgentError::Io(e)),
            },
            s = child.wait(), if exit.is_none() => {
                exit = Some(s.map_err(AgentError::Io)?);
                drain_until = Some(tokio::time::Instant::now() + DRAIN_AFTER_EXIT);
            },
            _ = tokio::time::sleep_until(deadline), if drain_until.is_some() => break,
        }
    }

    for buf in [&mut out_buf, &mut err_buf] {
        if !buf.is_empty() {
            on_line(&take_line(buf));
        }
    }

    match exit {
        Some(s) => Ok(s),
        None => child.wait().await.map_err(AgentError::Io),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    Exited(i32),
    TimedOut,
}

const GROUP_KILL_GRACE: Duration = Duration::from_secs(5);

struct ProcessGroup {
    pgid: Option<u32>,
    grace: Duration,
}

impl ProcessGroup {
    fn signal(&self, kill: bool) {
        if let Some(pgid) = self.pgid {
            signal_group(pgid, kill);
        }
    }

    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let Some(pgid) = self.pgid.take() else {
            return;
        };
        signal_group(pgid, false);
        let grace = self.grace;
        let later = std::thread::Builder::new().spawn(move || {
            std::thread::sleep(grace);
            signal_group(pgid, true);
        });
        if later.is_err() {
            signal_group(pgid, true);
        }
    }
}

#[cfg(unix)]
fn signal_group(pgid: u32, kill: bool) {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;
    let signal = if kill { Signal::SIGKILL } else { Signal::SIGTERM };
    let _ = killpg(Pid::from_raw(pgid as i32), signal);
}

#[cfg(not(unix))]
fn signal_group(_pgid: u32, _kill: bool) {}

pub async fn run_streaming_limited<S, I, E, K, V, F>(
    cmd: &str,
    args: I,
    envs: E,
    limit: Duration,
    on_line: F,
) -> AgentResult<Ended>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    E: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
    F: FnMut(&str) + Send,
{
    run_streaming_group(cmd, args, envs, limit, GROUP_KILL_GRACE, on_line).await
}

async fn run_streaming_group<S, I, E, K, V, F>(
    cmd: &str,
    args: I,
    envs: E,
    limit: Duration,
    grace: Duration,
    mut on_line: F,
) -> AgentResult<Ended>
where
    S: AsRef<OsStr>,
    I: IntoIterator<Item = S>,
    E: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
    F: FnMut(&str) + Send,
{
    let mut command = command(cmd, args);
    for (k, v) in envs {
        command.env(k, v);
    }
    stream_group(command, limit, grace, &mut on_line).await
}

pub async fn run_streaming_as_user<F>(
    argv: &[String],
    envs: &[(String, String)],
    dir: &std::path::Path,
    (uid, gid): (u32, u32),
    limit: Duration,
    mut on_line: F,
) -> AgentResult<Ended>
where
    F: FnMut(&str) + Send,
{
    let mut command = command("/bin/sh", ["-c", r#"umask 022; exec "$@""#, "sh"]);
    command.args(argv).current_dir(dir).env_clear().envs(envs.iter().map(|(k, v)| (k, v)));
    #[cfg(unix)]
    command.uid(uid).gid(gid);
    #[cfg(not(unix))]
    let _ = (uid, gid);
    stream_group(command, limit, GROUP_KILL_GRACE, &mut on_line).await
}

async fn stream_group<F>(
    mut command: Command,
    limit: Duration,
    grace: Duration,
    on_line: &mut F,
) -> AgentResult<Ended>
where
    F: FnMut(&str) + Send,
{
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(AgentError::Io)?;
    let mut group = ProcessGroup { pgid: child.id(), grace };

    {
        let streamed = stream_child(&mut child, on_line);
        tokio::pin!(streamed);
        if let Ok(status) = tokio::time::timeout(limit, &mut streamed).await {
            let status = status?;
            group.disarm();
            return Ok(Ended::Exited(status.code().unwrap_or(-1)));
        }
        group.signal(false);
        let _ = tokio::time::timeout(grace, &mut streamed).await;
    }
    group.signal(true);
    let _ = child.kill().await;
    group.disarm();
    Ok(Ended::TimedOut)
}

fn take_line(buf: &mut Vec<u8>) -> String {
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    let line = String::from_utf8_lossy(buf).into_owned();
    buf.clear();
    line
}

#[cfg(all(test, unix))]
mod tests {
    use super::{run, run_envs, run_streaming, run_streaming_as_user, run_streaming_group, run_streaming_limited, run_with_input, Ended};
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn as_user_drops_root_and_sees_only_the_given_env() {
        if !nix::unistd::geteuid().is_root() {
            return;
        }
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let argv = ["sh", "-c", "id -u; id -G; umask; env | sort; echo $1", "x", "a b;$HOME"].map(String::from);
        let envs = [("PATH", "/usr/bin:/bin"), ("SECRET", "s")].map(|(k, v)| (k.to_string(), v.to_string()));
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut lines = Vec::new();
        let ended = run_streaming_as_user(&argv, &envs, dir.path(), (65534, 65534), Duration::from_secs(20), |l| {
            lines.push(l.to_string())
        })
        .await
        .unwrap();
        assert_eq!(ended, Ended::Exited(0));
        assert_eq!(&lines[..3], ["65534", "65534", "0022"]);
        assert_eq!(lines.last().unwrap(), "a b;$HOME");
        assert!(lines.contains(&"SECRET=s".to_string()));
        assert!(!lines.iter().any(|l| l.starts_with("HOME=") || l.starts_with("CARGO")));
    }

    #[tokio::test]
    async fn run_returns_when_a_background_child_keeps_the_pipes() {
        let started = Instant::now();
        let out = run("sh", ["-c", "sleep 30 & echo done"]).await.unwrap();
        assert_eq!(out.stdout.trim(), "done");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn streaming_returns_when_a_background_child_keeps_the_pipes() {
        let started = Instant::now();
        let mut lines = Vec::new();
        let code = run_streaming("sh", ["-c", "echo one; echo two >&2; sleep 30 &"], |l| {
            lines.push(l.to_string())
        })
        .await
        .unwrap();
        assert_eq!(code, 0);
        assert!(lines.contains(&"one".to_string()) && lines.contains(&"two".to_string()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn streaming_survives_output_that_is_not_utf8() {
        let mut lines = Vec::new();
        let code = run_streaming(
            "sh",
            ["-c", r"printf 'caf\351\r\n'; printf 'ok\n'; printf 'tail' >&2"],
            |l| lines.push(l.to_string()),
        )
        .await
        .unwrap();
        assert_eq!(code, 0);
        assert!(lines.contains(&"caf\u{fffd}".to_string()), "{lines:?}");
        assert!(lines.contains(&"ok".to_string()) && lines.contains(&"tail".to_string()));
    }

    #[tokio::test]
    async fn children_do_not_inherit_the_agent_secrets() {
        std::env::set_var("JWT_SECRET", "panel-secret");
        std::env::set_var("RESTIC_PASSWORD", "inherited");
        let show = ["-c", "echo ${JWT_SECRET:-none} ${RESTIC_PASSWORD:-none}"];
        let out = run("sh", show).await.unwrap();
        assert_eq!(out.stdout.trim(), "none none");
        let out = run_envs("sh", show, [("RESTIC_PASSWORD", "explicit")]).await.unwrap();
        assert_eq!(out.stdout.trim(), "none explicit");
    }

    fn running(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'),
            Err(_) => false,
        }
    }

    async fn gone(pid: &str) -> bool {
        for _ in 0..50 {
            if !running(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    const NO_ENV: [(&str, &str); 0] = [];

    #[tokio::test]
    async fn a_command_past_its_limit_is_stopped_with_its_children() {
        let mut lines = Vec::new();
        let started = Instant::now();
        let ended = run_streaming_limited(
            "sh",
            ["-c", "sleep 300 & echo $!; wait"],
            NO_ENV,
            Duration::from_millis(400),
            |l| lines.push(l.to_string()),
        )
        .await
        .unwrap();
        assert_eq!(ended, Ended::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(gone(&lines[0]).await, "the child {} outlived the command", lines[0]);
    }

    #[tokio::test]
    async fn children_that_ignore_sigterm_are_killed() {
        let mut lines = Vec::new();
        let ended = run_streaming_group(
            "sh",
            ["-c", "trap '' TERM; sleep 300 & echo $!; wait; sleep 300"],
            NO_ENV,
            Duration::from_millis(400),
            Duration::from_millis(300),
            |l| lines.push(l.to_string()),
        )
        .await
        .unwrap();
        assert_eq!(ended, Ended::TimedOut);
        assert!(gone(&lines[0]).await, "the child {} outlived the command", lines[0]);
    }

    #[tokio::test]
    async fn dropping_a_limited_command_stops_its_children() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let run = tokio::spawn(async move {
            run_streaming_limited(
                "sh",
                ["-c", "sleep 300 & echo $!; wait"],
                NO_ENV,
                Duration::from_secs(300),
                move |l| {
                    let _ = tx.send(l.to_string());
                },
            )
            .await
        });
        let pid = rx.recv().await.unwrap();
        assert!(running(&pid));
        run.abort();
        assert!(gone(&pid).await, "the child {pid} outlived the dropped command");
    }

    #[tokio::test]
    async fn a_limited_command_that_ends_in_time_reports_its_exit_code() {
        let mut lines = Vec::new();
        let ended = run_streaming_limited(
            "sh",
            ["-c", "echo $WHO; echo err >&2; exit 7"],
            [("WHO", "builder")],
            Duration::from_secs(30),
            |l| lines.push(l.to_string()),
        )
        .await
        .unwrap();
        assert_eq!(ended, Ended::Exited(7));
        assert!(lines.contains(&"builder".to_string()) && lines.contains(&"err".to_string()));
    }

    #[tokio::test]
    async fn input_larger_than_a_pipe_does_not_deadlock_with_the_output() {
        let input = "0123456789abcdef".repeat(64 * 1024);
        let out = tokio::time::timeout(Duration::from_secs(20), run_with_input("cat", [""; 0], &input))
            .await
            .expect("run_with_input hung")
            .unwrap();
        assert_eq!(out.stdout.len(), input.len());
        assert_eq!(out.stdout, input);
    }

    #[tokio::test]
    async fn a_failed_command_with_unread_input_reports_its_own_error() {
        let input = "x".repeat(1024 * 1024);
        let err = run_with_input("sh", ["-c", "echo refused >&2; exit 4"], &input).await.unwrap_err();
        assert!(err.to_string().contains("refused"), "{err}");
        assert!(run_with_input("true", [""; 0], &input).await.is_err());
        let out = run_with_input("sh", ["-c", "sleep 0.3; echo ok"], "tiny").await.unwrap();
        assert_eq!(out.stdout.trim(), "ok");
    }

    #[tokio::test]
    async fn run_reports_failure_with_stderr() {
        let err = run("sh", ["-c", "echo boom >&2; exit 3"]).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("boom") || msg.contains('3'), "{msg}");
    }
}
