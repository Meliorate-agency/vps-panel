use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::handlers::apps::{
    build_env_for, lookup_app, normalize_checkout_owner, protect_apps_root, refuse_if_app_task_running, ArtifactSnapshot,
};
use crate::handlers::docker_apps;
use crate::ipc::TaskAccepted;
use crate::ipc::tasks::TaskHandle;
use crate::state::AppState;
use crate::validate::validate_name;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

pub const COMMAND_TASK_PREFIX: &str = "apps.command:";

const COMMAND_LIMIT: Duration = Duration::from_secs(docker_apps::BUILD_TIMEOUT_SECS);
const MAX_COMMAND_LEN: usize = 200;
const MAX_SHELL_LEN: usize = 8000;
const MAX_SHOWN_LEN: usize = 200;
const BASE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const MIN_HIDDEN_LEN: usize = 8;
const PACKAGE_MANAGERS: &[&str] = &["npm", "pnpm", "yarn", "bun"];
const INSTALL_VERBS: &[&str] = &["ci", "install", "i", "clean-install"];

#[derive(Deserialize)]
pub struct RunCommand {
    pub command: String,
    #[serde(default)]
    pub shell: bool,
}

struct Command {
    argv: Vec<String>,
    text: String,
    shell: bool,
    install: bool,
    clean: bool,
    build: bool,
}

impl Command {
    fn listed(command: &str) -> AgentResult<Self> {
        let argv = parse_command(command)?;
        Ok(Command {
            text: argv.join(" "),
            shell: false,
            install: is_install(&argv),
            clean: starts_clean(&argv),
            build: replaces_build(&argv),
            argv,
        })
    }

    fn shell(command: &str) -> AgentResult<Self> {
        let text = command.trim();
        if text.is_empty() {
            return Err(AgentError::Invalid("command must not be empty".into()));
        }
        if text.len() > MAX_SHELL_LEN {
            return Err(AgentError::Invalid(format!("command is too long (at most {MAX_SHELL_LEN} bytes)")));
        }
        if text.contains('\0') {
            return Err(AgentError::Invalid("command must not contain null bytes".into()));
        }
        let simple = parse_command(text).ok();
        Ok(Command {
            argv: vec!["/bin/bash".into(), "-c".into(), text.to_string()],
            text: text.to_string(),
            shell: true,
            install: simple.as_deref().is_some_and(is_install),
            clean: simple.as_deref().is_some_and(starts_clean),
            build: script_replaces_build(text),
        })
    }

    fn shown(&self) -> String {
        let first = self.text.lines().next().unwrap_or_default();
        let short: String = first.chars().take(MAX_SHOWN_LEN).collect();
        if short.len() < self.text.len() {
            format!("{short}...")
        } else {
            short
        }
    }
}

struct RunAs {
    uid: u32,
    gid: u32,
    name: String,
    home: String,
}

pub async fn run(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<RunCommand>,
) -> AgentResult<Json<TaskAccepted>> {
    validate_name(&name)?;
    let command = if req.shell { Command::shell(&req.command)? } else { Command::listed(&req.command)? };
    let (_, _, source_dir) = lookup_app(&state, &name).await.ok_or(AgentError::NotFound)?;
    if docker_apps::is_docker_app(&name) {
        return Err(AgentError::Invalid(format!(
            "{name} is a Docker app: commands run in the source folder of Node.js apps only"
        )));
    }
    if source_dir.is_empty() || !PathBuf::from(&source_dir).is_dir() {
        return Err(AgentError::Invalid(format!("{name} has no source folder to run a command in")));
    }
    let run_as = apps_user(state.config.apps_uid, state.config.apps_gid)?;
    refuse_if_app_task_running(&state, &name)?;
    let task = state.tasks.create(&format!("{COMMAND_TASK_PREFIX}{name}"));
    let task_id = task.id.clone();
    let cfg = state.config.clone();
    tokio::spawn(async move {
        task.start();
        protect_apps_root().await;
        normalize_checkout_owner(&cfg, &source_dir).await;
        match run_in_app(&name, &source_dir, &command, &run_as, &task).await {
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

pub(crate) struct BeforeRestart {
    command: Command,
    run_as: RunAs,
}

impl BeforeRestart {
    pub(crate) fn new(cfg: &crate::config::Config, command: &str) -> AgentResult<Self> {
        let refused = |e: AgentError| {
            AgentError::Invalid(format!(
                "the command to run before restart cannot be run ({e}): choose another one on the app's page"
            ))
        };
        Ok(BeforeRestart {
            command: Command::listed(command).map_err(refused)?,
            run_as: apps_user(cfg.apps_uid, cfg.apps_gid).map_err(refused)?,
        })
    }

    pub(crate) async fn run(&self, name: &str, source_dir: &str, task: &TaskHandle) -> AgentResult<()> {
        task.log("the build is ready; next is the command set to run before the restart");
        execute(name, source_dir, &self.command, &self.run_as, task).await
    }
}

fn parse_command(command: &str) -> AgentResult<Vec<String>> {
    if command.len() > MAX_COMMAND_LEN {
        return Err(AgentError::Invalid(format!("command is too long (at most {MAX_COMMAND_LEN} characters)")));
    }
    let argv: Vec<String> = command.split(' ').filter(|w| !w.is_empty()).map(str::to_string).collect();
    let Some(program) = argv.first() else {
        return Err(AgentError::Invalid("command must not be empty".into()));
    };
    let plain = |w: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || "_@:./=,+%-".contains(c));
    if !argv.iter().all(|w| plain(w)) {
        return Err(AgentError::Invalid(
            "command may hold only letters, digits, spaces and _ @ : . / = , + % - (it does not go through a shell)".into(),
        ));
    }
    let named = program.strip_prefix("./").unwrap_or(program);
    if program.contains('=') || !named.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(AgentError::Invalid("command must start with a program name, such as npm".into()));
    }
    Ok(argv)
}

fn is_install(argv: &[String]) -> bool {
    let Some((program, rest)) = argv.split_first() else {
        return false;
    };
    if !PACKAGE_MANAGERS.contains(&program.as_str()) {
        return false;
    }
    match rest.iter().find(|a| !a.starts_with('-')) {
        Some(verb) => INSTALL_VERBS.contains(&verb.as_str()),
        None => program == "yarn",
    }
}

fn starts_clean(argv: &[String]) -> bool {
    argv.first().is_some_and(|p| p == "npm")
        && argv
            .iter()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .is_some_and(|verb| verb == "ci" || verb == "clean-install")
}

fn replaces_build(argv: &[String]) -> bool {
    is_install(argv) || argv.iter().skip(1).any(|a| a.contains("build"))
}

fn script_replaces_build(script: &str) -> bool {
    script
        .split(|c: char| ";&|()\n".contains(c))
        .map(|part| part.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .any(|words| match words.iter().position(|w| PACKAGE_MANAGERS.contains(&w.as_str())) {
            Some(at) => replaces_build(&words[at..]),
            None => replaces_build(&words),
        })
}

#[cfg(unix)]
fn apps_user(uid: u32, gid: u32) -> AgentResult<RunAs> {
    if uid == 0 || gid == 0 {
        return Err(AgentError::Invalid(
            "this server has no apps user, and commands are never run as root".into(),
        ));
    }
    let user = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwuid({uid}): {e}")))?
        .ok_or_else(|| AgentError::Invalid(format!("no user has uid {uid}")))?;
    Ok(RunAs { uid, gid, name: user.name, home: super::apps::home_for(&user.dir.display().to_string()) })
}

#[cfg(not(unix))]
fn apps_user(_uid: u32, _gid: u32) -> AgentResult<RunAs> {
    Err(AgentError::Invalid("commands need a Unix server".into()))
}

fn hidden_values(env: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = env
        .iter()
        .filter(|(key, _)| key != "NODE_ENV")
        .flat_map(|(key, value)| value.lines().map(move |l| (key.clone(), l.trim().to_string())))
        .filter(|(_, value)| value.len() >= MIN_HIDDEN_LEN)
        .collect();
    out.sort_by_key(|(_, value)| std::cmp::Reverse(value.len()));
    out
}

fn hide(line: &str, hidden: &[(String, String)]) -> String {
    let mut line = line.to_string();
    for (key, value) in hidden {
        if line.contains(value.as_str()) {
            line = line.replace(value.as_str(), &format!("[{key}]"));
        }
    }
    line
}

async fn run_in_app(
    name: &str,
    source_dir: &str,
    command: &Command,
    run_as: &RunAs,
    task: &TaskHandle,
) -> AgentResult<()> {
    if !command.build {
        return execute(name, source_dir, command, run_as, task).await;
    }
    let snapshot = ArtifactSnapshot::take(name, source_dir, task).await;
    if !command.clean {
        snapshot.separate_modules(task).await;
    }
    let done = execute(name, source_dir, command, run_as, task).await;
    if done.is_ok() {
        snapshot.discard().await;
        task.log("the app was not restarted: a running app picks this up at its next restart");
    } else {
        snapshot.restore(task).await;
    }
    done
}

async fn execute(
    name: &str,
    source_dir: &str,
    command: &Command,
    run_as: &RunAs,
    task: &TaskHandle,
) -> AgentResult<()> {
    let app_env = build_env_for(name).await;
    let hidden = hidden_values(&app_env);
    let mut envs = vec![
        ("PATH".to_string(), BASE_PATH.to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
        ("TERM".to_string(), "dumb".to_string()),
        ("NO_COLOR".to_string(), "1".to_string()),
    ];
    if !command.shell {
        envs.push(("npm_config_yes".to_string(), "false".to_string()));
    }
    if !command.install {
        envs.extend(app_env);
    }
    envs.push(("HOME".to_string(), run_as.home.clone()));
    envs.push(("USER".to_string(), run_as.name.clone()));
    envs.push(("LOGNAME".to_string(), run_as.name.clone()));

    let shown = hide(&command.shown(), &hidden);
    task.log(format!("running {} in {source_dir} as {}", hide(&command.text, &hidden), run_as.name));
    let ended = exec::run_streaming_as_user(
        &command.argv,
        &envs,
        std::path::Path::new(source_dir),
        (run_as.uid, run_as.gid),
        COMMAND_LIMIT,
        |line| task.log(hide(line, &hidden)),
    )
    .await;
    let failure = match ended {
        Ok(exec::Ended::Exited(0)) => return Ok(()),
        Ok(exec::Ended::Exited(code)) => format!("{shown} exited with code {code}"),
        Ok(exec::Ended::TimedOut) => format!(
            "{shown} was still running after {} minutes and was stopped",
            COMMAND_LIMIT.as_secs() / 60
        ),
        Err(e) => format!("{shown} could not be run: {e}"),
    };
    Err(AgentError::Other(anyhow::anyhow!("{failure}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        parse_command(s).unwrap()
    }

    #[test]
    fn plain_commands_are_split_into_words() {
        assert_eq!(argv("npm run db:migrate"), ["npm", "run", "db:migrate"]);
        assert_eq!(argv(" npx  prisma migrate deploy "), ["npx", "prisma", "migrate", "deploy"]);
        assert_eq!(argv("./scripts/seed.sh --env=prod"), ["./scripts/seed.sh", "--env=prod"]);
    }

    #[test]
    fn shell_syntax_is_refused() {
        for bad in [
            "", "   ", "npm run a && npm run b", "npm run a; id", "npm run a | tee x", "echo $HOME", "echo `id`",
            "npm run 'a b'", "npm run \"a\"", "cat < x", "ls *", "npm run a\nid", "npm\trun a", "FOO=1 npm run a",
            "-c id", "../x", "/bin/sh", "npm run é",
        ] {
            assert!(parse_command(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(parse_command(&"a".repeat(MAX_COMMAND_LEN + 1)).is_err());
    }

    #[test]
    fn installs_and_builds_are_told_apart_from_the_rest() {
        for c in ["npm ci", "npm install", "npm --no-audit i", "pnpm install --frozen-lockfile", "yarn"] {
            assert!(is_install(&argv(c)), "{c}");
            assert!(replaces_build(&argv(c)), "{c}");
        }
        for c in ["npm run build", "npx next build", "yarn build:prod"] {
            assert!(!is_install(&argv(c)), "{c}");
            assert!(replaces_build(&argv(c)), "{c}");
        }
        for c in ["npm run db:migrate", "npx prisma migrate deploy", "yarn migrate", "npm run install-hooks"] {
            assert!(!is_install(&argv(c)), "{c}");
            assert!(!replaces_build(&argv(c)), "{c}");
        }
    }

    #[test]
    fn a_shell_command_is_passed_on_whole() {
        let c = Command::shell(" cd sub && FOO=1 npm test | tee 'a b' ").unwrap();
        assert_eq!(c.argv, ["/bin/bash", "-c", "cd sub && FOO=1 npm test | tee 'a b'"]);
        assert!(!c.install && !c.build);
        assert!(Command::shell("  ").is_err());
        assert!(Command::shell("a\0b").is_err());
        assert!(Command::shell(&"a".repeat(MAX_SHELL_LEN + 1)).is_err());
        assert_eq!(Command::shell("echo one\necho two").unwrap().shown(), "echo one...");
        assert_eq!(Command::shell("echo one").unwrap().shown(), "echo one");
    }

    #[test]
    fn shell_installs_and_builds_are_recognised() {
        let c = Command::shell("npm ci").unwrap();
        assert!(c.install && c.clean && c.build);
        for s in ["npm ci && npm run build", "cd web; NODE_ENV=x pnpm install", "(yarn)", "npx next build"] {
            let c = Command::shell(s).unwrap();
            assert!(c.build && !c.install && !c.clean, "{s}");
        }
        for s in ["ls -la", "npm run db:migrate && node x.js", "psql -c 'select 1'"] {
            assert!(!Command::shell(s).unwrap().build, "{s}");
        }
    }

    #[test]
    fn env_values_are_hidden_in_the_log() {
        let kv = |k: &str, v: &str| (k.to_string(), v.to_string());
        let hidden = hidden_values(&[
            kv("NODE_ENV", "production"),
            kv("PORT", "3000"),
            kv("SECRET", "abcdefgh"),
            kv("DATABASE_URL", "postgres://u:abcdefgh@db/x"),
            kv("KEY", "first-line-1\nsecond-line-2"),
        ]);
        assert_eq!(
            hide("production 3000 postgres://u:abcdefgh@db/x abcdefgh second-line-2", &hidden),
            "production 3000 [DATABASE_URL] [SECRET] [KEY]"
        );
    }

    #[test]
    fn only_a_clean_install_leaves_saved_packages_alone() {
        for c in ["npm ci", "npm --no-audit ci", "npm clean-install"] {
            assert!(starts_clean(&argv(c)), "{c}");
        }
        for c in ["npm install", "npm run build", "pnpm install", "yarn", "npm run ci"] {
            assert!(!starts_clean(&argv(c)), "{c}");
        }
    }

    #[tokio::test]
    async fn the_command_before_restart_reports_a_failure() {
        let nobody = nix::unistd::User::from_name("nobody").ok().flatten();
        let (true, Some(user)) = (nix::unistd::getuid().is_root(), nobody) else { return };
        let db = tempfile::tempdir().unwrap();
        let panel = crate::db::PanelDb::open(&db.path().join("panel.db")).unwrap();
        panel
            .with(|c| {
                c.execute_batch(
                    "CREATE TABLE tasks (id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL,
                     started_at TEXT NOT NULL, finished_at TEXT, log_blob TEXT NOT NULL DEFAULT '');",
                )
            })
            .unwrap();
        let task = crate::ipc::tasks::TaskTracker::new(panel).create("apps.update:web");
        let app = tempfile::tempdir().unwrap();
        std::os::unix::fs::chown(app.path(), Some(user.uid.as_raw()), Some(user.gid.as_raw())).unwrap();
        let dir = app.path().to_str().unwrap();
        let step = |command: &str| BeforeRestart {
            command: Command::listed(command).unwrap(),
            run_as: apps_user(user.uid.as_raw(), user.gid.as_raw()).unwrap(),
        };
        step("touch migrated").run("no-such-app-here", dir, &task).await.unwrap();
        assert!(app.path().join("migrated").exists());
        assert!(step("false").run("no-such-app-here", dir, &task).await.is_err());
        assert!(step("no-such-program-here").run("no-such-app-here", dir, &task).await.is_err());
        task.finish(true);
    }

    #[test]
    fn commands_never_run_as_root() {
        assert!(apps_user(0, 0).is_err());
        assert!(apps_user(1000, 0).is_err());
    }
}
