use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::ipc::tasks::TaskHandle;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

pub const MIRROR_ROOT: &str = "/var/lib/vps-panel-git";

pub fn mirror_path(app: &str) -> String {
    format!("{MIRROR_ROOT}/{app}.git")
}

#[derive(Clone, Debug)]
pub struct Owner {
    pub name: String,
    pub home: String,
    pub gid: u32,
}

pub fn owner_of(dir: &Path) -> AgentResult<Option<Owner>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(dir.join(".git"))
            .or_else(|_| std::fs::symlink_metadata(dir))
            .map_err(AgentError::Io)?;
        owner_for_uid(meta.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(None)
    }
}

pub fn owner_for_uid(uid: u32) -> AgentResult<Option<Owner>> {
    if uid == 0 {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        let user = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
            .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwuid({uid}): {e}")))?
            .ok_or_else(|| AgentError::Invalid(format!("no user has uid {uid}")))?;
        Ok(Some(Owner {
            name: user.name,
            home: user.dir.display().to_string(),
            gid: user.gid.as_raw(),
        }))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

const OWNER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub fn owner_git_argv(
    owner: Option<&Owner>,
    dir: Option<&str>,
    mirror: Option<&str>,
    args: &[&str],
) -> (String, Vec<String>) {
    let mut git: Vec<String> = Vec::new();
    if let Some(m) = mirror {
        git.push("-c".into());
        git.push(format!("safe.directory={m}"));
    }
    if let Some(d) = dir {
        git.push("-C".into());
        git.push(d.into());
    }
    git.extend(args.iter().map(|a| a.to_string()));
    match owner {
        None => ("git".into(), git),
        Some(o) => {
            let mut argv: Vec<String> = vec![
                "-u".into(),
                o.name.clone(),
                "--".into(),
                "env".into(),
                "-i".into(),
                format!("HOME={}", o.home),
                format!("PATH={OWNER_PATH}"),
                "GIT_TERMINAL_PROMPT=0".into(),
                "git".into(),
            ];
            argv.extend(git);
            ("runuser".into(), argv)
        }
    }
}

pub async fn owner_git(
    owner: Option<&Owner>,
    dir: Option<&str>,
    mirror: Option<&str>,
    args: &[&str],
) -> AgentResult<exec::ExecOutput> {
    let (cmd, argv) = owner_git_argv(owner, dir, mirror, args);
    exec::run(&cmd, &argv).await
}

pub async fn owner_git_logged(
    owner: Option<&Owner>,
    dir: Option<&str>,
    mirror: Option<&str>,
    args: &[&str],
    task: &TaskHandle,
) -> AgentResult<()> {
    let (cmd, argv) = owner_git_argv(owner, dir, mirror, args);
    logged(&cmd, &argv, task).await
}

async fn logged(cmd: &str, argv: &[String], task: &TaskHandle) -> AgentResult<()> {
    let code = exec::run_streaming(cmd, argv, |l| task.log(l.to_string())).await?;
    if code != 0 {
        return Err(AgentError::Subprocess {
            cmd: cmd.to_string(),
            code,
            stderr: format!("{cmd} exited with code {code} (see task log above)"),
        });
    }
    Ok(())
}

fn mirror_lock(app: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut map = LOCKS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    map.entry(app.to_string()).or_default().clone()
}

pub async fn update_mirror(
    app: &str,
    url: &str,
    group: Option<u32>,
    task: Option<&TaskHandle>,
) -> AgentResult<String> {
    let lock = mirror_lock(app);
    let _guard = lock.lock().await;
    let mirror = mirror_path(app);
    fs_atomic::ensure_dir(Path::new(MIRROR_ROOT), 0o711).await?;
    remove_leftovers(app).await;

    if !Path::new(&mirror).join("HEAD").exists() {
        let _ = tokio::fs::remove_dir_all(&mirror).await;
        let tmp = format!("{mirror}.tmp-{}", uuid::Uuid::new_v4().simple());
        if let Some(t) = task {
            t.log(format!("mirroring {url}"));
        }
        let made = async {
            root_git(&["clone", "--bare", "--config", "core.sharedRepository=0640", "--", url, &tmp], task)
                .await?;
            exec::run(
                "git",
                ["--git-dir", &tmp, "config", "remote.origin.fetch", "+refs/heads/*:refs/heads/*"],
            )
            .await?;
            match group {
                Some(gid) => share_with_group(&tmp, gid).await?,
                None => fs_atomic::chmod(Path::new(&tmp), 0o2750).await?,
            }
            tokio::fs::rename(&tmp, &mirror).await.map_err(AgentError::Io)
        }
        .await;
        if let Err(e) = made {
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            return Err(access_hint(e));
        }
    } else {
        let current = exec::run("git", ["--git-dir", &mirror, "remote", "get-url", "origin"])
            .await
            .map(|o| o.stdout.trim().to_string())
            .ok();
        if current.as_deref() != Some(url) {
            exec::run("git", ["--git-dir", &mirror, "remote", "set-url", "origin", url]).await?;
        }
        root_git(&["--git-dir", &mirror, "fetch", "--prune", "origin"], task)
            .await
            .map_err(access_hint)?;
        if let Some(gid) = group {
            if !shared_with(&mirror, gid).await {
                if let Some(t) = task {
                    t.log(format!("making {mirror} readable for the checkout's owner again"));
                }
                share_with_group(&mirror, gid).await?;
            }
        }
    }
    Ok(mirror)
}

fn access_hint(e: AgentError) -> AgentError {
    let text = e.to_string();
    let low = text.to_lowercase();
    let hint = if low.contains("repository not found") || low.contains("does not appear to be a git repository") {
        "the repository is not there under that URL, or it is private and this server cannot read it. \
         Check the Repository URL on the app's page; for a private repository add this server's public key \
         (SSH keys in the panel, or /root/.ssh/*.pub) to it as a deploy key, and use the SSH form of the URL \
         (git@github.com:owner/repo.git)."
            .to_string()
    } else if low.contains("permission denied (publickey)") {
        "this server's SSH key is not authorized for that repository: add its public key (SSH keys in the \
         panel) as a deploy key on the repository, or as a key on the account that owns it."
            .to_string()
    } else if low.contains("authentication failed") {
        "the remote refused these credentials. For a private repository over https a token in the URL expires; \
         the SSH form (git@host:owner/repo.git) with a deploy key does not."
            .to_string()
    } else if let Some(host) = unresolved_host(&text) {
        if host.contains('.') {
            format!(
                "'{host}' did not resolve. Check the host in the app's Repository URL, and that this \
                 server can reach DNS."
            )
        } else {
            format!(
                "'{host}' is not a host name, so it is an SSH Host alias - and ssh found no block for it. \
                 App repositories are fetched as root, so the alias has to be in /root/.ssh/config: on the \
                 SSH keys page generate the keypair for the user root, name it '{host}', and add its public \
                 key to the repository as a deploy key. A key generated for another account (apps) is not \
                 used here."
            )
        }
    } else {
        return e;
    };
    AgentError::Invalid(format!("{text}\n\nWhat this usually means: {hint}"))
}

fn unresolved_host(text: &str) -> Option<&str> {
    const MARK: &str = "could not resolve hostname ";
    let at = text.to_ascii_lowercase().find(MARK)? + MARK.len();
    let rest = &text[at..];
    let end = rest
        .find(|c: char| c == ':' || c.is_whitespace())
        .unwrap_or(rest.len());
    let host = &rest[..end];
    (!host.is_empty()).then_some(host)
}

async fn share_with_group(path: &str, gid: u32) -> AgentResult<()> {
    exec::run("chgrp", ["-hR", &gid.to_string(), path]).await?;
    exec::run("chmod", ["-R", "g+rX,o-rwx", path]).await?;
    exec::run("find", [path, "-type", "d", "-exec", "chmod", "g+s", "{}", "+"]).await?;
    Ok(())
}

async fn shared_with(path: &str, gid: u32) -> bool {
    let gid = gid.to_string();
    let out = exec::run(
        "find",
        [
            path, "(", "!", "-group", &gid, "-o", "-type", "d", "!", "-perm", "-2000", "-o", "!",
            "-perm", "-g+r", ")", "-print", "-quit",
        ],
    )
    .await;
    matches!(out, Ok(o) if o.stdout.trim().is_empty())
}

#[cfg(unix)]
pub(crate) async fn owned_by(path: &str, uid: u32) -> bool {
    let out = exec::run("find", [path, "!", "-uid", &uid.to_string(), "-print", "-quit"]).await;
    !matches!(out, Ok(o) if !o.stdout.trim().is_empty())
}

async fn remove_leftovers(app: &str) {
    let prefix = format!("{app}.git.tmp-");
    let Ok(mut rd) = tokio::fs::read_dir(MIRROR_ROOT).await else {
        return;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

async fn root_git(args: &[&str], task: Option<&TaskHandle>) -> AgentResult<()> {
    match task {
        Some(t) => {
            let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            logged("git", &argv, t).await
        }
        None => exec::run("git", args).await.map(|_| ()),
    }
}

pub async fn mirror_url(app: &str) -> Option<String> {
    let mirror = mirror_path(app);
    if !Path::new(&mirror).join("HEAD").exists() {
        return None;
    }
    exec::run("git", ["--git-dir", &mirror, "remote", "get-url", "origin"])
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|u| !u.is_empty())
}

pub async fn trust_mirror(owner: Option<&Owner>, mirror: &str) -> AgentResult<()> {
    if owner.is_none() {
        return Ok(());
    }
    let listed = owner_git(owner, None, None, &["config", "--global", "--get-all", "safe.directory"])
        .await
        .map(|o| o.stdout)
        .unwrap_or_default();
    if listed.lines().any(|l| l.trim() == mirror || l.trim() == "*") {
        return Ok(());
    }
    owner_git(owner, None, None, &["config", "--global", "--add", "safe.directory", mirror]).await?;
    Ok(())
}

pub async fn point_origin_at_mirror(owner: Option<&Owner>, dir: &str, mirror: &str) -> AgentResult<()> {
    trust_mirror(owner, mirror).await?;
    let current = owner_git(owner, Some(dir), None, &["remote", "get-url", "origin"])
        .await
        .map(|o| o.stdout.trim().to_string())
        .ok();
    if current.as_deref() == Some(mirror) {
        return Ok(());
    }
    let verb = if current.is_some() { "set-url" } else { "add" };
    owner_git(owner, Some(dir), None, &["remote", verb, "origin", mirror]).await?;
    Ok(())
}

pub async fn head_commit(dir: &str) -> Option<String> {
    let owner = owner_of(Path::new(dir)).ok()?;
    owner_git(owner.as_ref(), Some(dir), None, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|c| is_commit(c))
}

pub fn is_commit(id: &str) -> bool {
    (40..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn short_commit(c: &str) -> &str {
    &c[..c.len().min(7)]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rollback {
    Unmoved,
    PutBack,
    Stuck,
}

impl Rollback {
    pub fn sentence(self) -> &'static str {
        match self {
            Rollback::Unmoved => "",
            Rollback::PutBack => ". The checkout is back on the previous commit too, so the update is still offered: fix it and run Update again",
            Rollback::Stuck => ". The checkout could not be put back on the previous commit (the log says why), so it stays on the new one",
        }
    }
}

pub async fn roll_back(dir: &str, commit: Option<&str>, task: &TaskHandle) -> Rollback {
    let Some(commit) = commit else {
        return Rollback::Unmoved;
    };
    match put_back(dir, commit).await {
        Ok(false) => Rollback::Unmoved,
        Ok(true) => {
            task.log(format!("put the checkout back on commit {}", short_commit(commit)));
            Rollback::PutBack
        }
        Err(e) => {
            task.log(format!(
                "could not put the checkout back on commit {}: {e}",
                short_commit(commit)
            ));
            Rollback::Stuck
        }
    }
}

async fn put_back(dir: &str, commit: &str) -> AgentResult<bool> {
    const PATHS_PER_CALL: usize = 200;
    let owner = owner_of(Path::new(dir))?;
    let owner = owner.as_ref();
    if head_commit(dir).await.as_deref() == Some(commit) {
        return Ok(false);
    }
    let names = |args: &'static [&'static str], from: String| async move {
        let mut full = vec!["diff", "--name-only", "--no-renames", "-z"];
        full.extend(args);
        full.extend(from.split(' '));
        let out = owner_git(owner, Some(dir), None, &full).await?;
        AgentResult::Ok(
            out.stdout
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect::<std::collections::BTreeSet<String>>(),
        )
    };
    let only_before = names(&["--diff-filter=D"], format!("{commit} HEAD")).await?;
    if let Some(taken) = only_before
        .iter()
        .find(|p| std::fs::symlink_metadata(Path::new(dir).join(p)).is_ok())
    {
        return Err(AgentError::Conflict(format!(
            "{taken} is not part of the new commit but is in the folder now, and it is not overwritten"
        )));
    }
    let pulled = names(&[], format!("{commit} HEAD")).await?;
    let edited = names(&[], "HEAD".to_string()).await?;
    let rewritten: Vec<&str> = pulled.intersection(&edited).map(String::as_str).collect();
    for part in rewritten.chunks(PATHS_PER_CALL) {
        let mut args = vec!["--literal-pathspecs", "checkout", "-q", "HEAD", "--"];
        args.extend(part);
        owner_git(owner, Some(dir), None, &args).await?;
    }
    owner_git(owner, Some(dir), None, &["reset", "-q", "--keep", commit]).await?;
    Ok(true)
}

pub async fn remove_mirror(app: &str) {
    let lock = mirror_lock(app);
    let _guard = lock.lock().await;
    let _ = tokio::fs::remove_dir_all(mirror_path(app)).await;
}

#[cfg(test)]
mod tests {
    use super::{access_hint, owner_git_argv, unresolved_host, Owner};
    use crate::error::AgentError;

    #[test]
    fn an_unknown_host_alias_points_at_roots_ssh_config() {
        let err = AgentError::Other(anyhow::anyhow!(
            "ssh: Could not resolve hostname github_example_web: Temporary failure in name resolution"
        ));
        let said = access_hint(err).to_string();
        assert!(said.contains("/root/.ssh/config"), "{said}");
        assert!(said.contains("github_example_web"), "{said}");
        assert!(said.contains("deploy key"), "{said}");

        let dns = AgentError::Other(anyhow::anyhow!(
            "ssh: Could not resolve hostname githbu.com: Name or service not known"
        ));
        let said = dns.to_string();
        let hinted = access_hint(AgentError::Other(anyhow::anyhow!(said.clone()))).to_string();
        assert!(hinted.contains("did not resolve"), "{hinted}");
        assert!(!hinted.contains("/root/.ssh/config"), "{hinted}");
    }

    #[test]
    fn the_unresolved_name_is_read_out_of_ssh_s_message() {
        assert_eq!(
            unresolved_host("ssh: Could not resolve hostname gh_alias: Temporary failure"),
            Some("gh_alias")
        );
        assert_eq!(unresolved_host("fatal: repository not found"), None);
    }

    #[test]
    fn owner_commands_drop_to_the_owner() {
        let owner = Owner { name: "apps".into(), home: "/srv/apps".into(), gid: 999 };
        let (cmd, argv) = owner_git_argv(
            Some(&owner),
            Some("/srv/apps/web"),
            Some("/var/lib/vps-panel-git/web.git"),
            &["pull", "--ff-only"],
        );
        assert_eq!(cmd, "runuser");
        assert_eq!(
            argv,
            [
                "-u", "apps", "--", "env", "-i", "HOME=/srv/apps",
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "GIT_TERMINAL_PROMPT=0", "git",
                "-c", "safe.directory=/var/lib/vps-panel-git/web.git",
                "-C", "/srv/apps/web", "pull", "--ff-only",
            ]
        );
        assert_eq!(argv.iter().position(|a| a == "-i"), Some(4));
        let (cmd, argv) = owner_git_argv(None, Some("/root/x"), None, &["status"]);
        assert_eq!(cmd, "git");
        assert_eq!(argv, ["-C", "/root/x", "status"]);
        assert!(!argv.iter().any(|a| a.contains("safe.directory=*")));
    }

    #[cfg(unix)]
    fn spare_group() -> Option<u32> {
        if nix::unistd::getuid().is_root() {
            return Some(4242);
        }
        let primary = nix::unistd::getgid();
        nix::unistd::getgroups().ok()?.into_iter().find(|g| *g != primary).map(|g| g.as_raw())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refs_fetched_later_stay_readable_by_the_owner_group() {
        use super::{share_with_group, shared_with};
        use std::os::unix::fs::MetadataExt;
        let Some(gid) = spare_group() else { return };
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(d)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let push = |msg: &str| {
            git(&["-C", "work", "commit", "-q", "--allow-empty", "-m", msg]);
            git(&["-C", "work", "push", "-q", "origin", "main"]);
            git(&["--git-dir", "mirror.git", "fetch", "-q", "--prune", "origin"]);
        };
        git(&["init", "-q", "--bare", "up.git"]);
        git(&["--git-dir", "up.git", "symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&["clone", "-q", "up.git", "work"]);
        git(&["-C", "work", "symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&["-C", "work", "commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["-C", "work", "push", "-q", "origin", "main"]);
        git(&["clone", "-q", "--bare", "--config", "core.sharedRepository=0640", "up.git", "mirror.git"]);
        git(&["--git-dir", "mirror.git", "config", "remote.origin.fetch", "+refs/heads/*:refs/heads/*"]);
        let mirror = d.join("mirror.git").display().to_string();
        let status = std::process::Command::new("chgrp").args(["-R", &gid.to_string(), &mirror]).status();
        assert!(status.unwrap().success());
        std::process::Command::new("chmod").args(["2750", &mirror]).status().unwrap();

        push("two");
        assert!(!shared_with(&mirror, gid).await, "a fetch into the old layout leaves the owner's group");
        share_with_group(&mirror, gid).await.unwrap();
        assert!(shared_with(&mirror, gid).await);

        push("three");
        assert!(shared_with(&mirror, gid).await, "later fetches keep the owner's group");
        let r = std::fs::metadata(d.join("mirror.git/refs/heads/main")).unwrap();
        assert_eq!(r.gid(), gid);
        assert_eq!(r.mode() & 0o040, 0o040);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_foreign_file_inside_git_is_not_owned() {
        use super::owned_by;
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(git.join("objects/ab")).unwrap();
        std::fs::write(git.join("index"), b"").unwrap();
        let path = git.display().to_string();
        let me = nix::unistd::getuid();
        assert!(owned_by(&path, me.as_raw()).await);
        assert!(owned_by(&format!("{path}/missing"), me.as_raw()).await);
        if me.is_root() {
            std::os::unix::fs::chown(git.join("index"), Some(4242), None).unwrap();
            assert!(!owned_by(&path, 0).await);
        } else {
            assert!(!owned_by(&path, me.as_raw() + 1).await);
        }
    }

    fn log_task() -> (tempfile::TempDir, crate::ipc::tasks::TaskHandle) {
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
        (db, task)
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn put(dir: &std::path::Path, file: &str, body: &str) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn text(dir: &std::path::Path, file: &str) -> String {
        std::fs::read_to_string(dir.join(file)).unwrap()
    }

    fn updated_checkout() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let tmp = tempfile::tempdir().unwrap();
        let up = tmp.path().join("up");
        std::fs::create_dir(&up).unwrap();
        git_in(&up, &["init", "-q"]);
        put(&up, ".gitignore", ".env\n");
        put(&up, "package-lock.json", "lock 1");
        put(&up, "app.js", "one");
        put(&up, "config.js", "shipped");
        put(&up, "old.txt", "only in one");
        git_in(&up, &["add", "-A"]);
        git_in(&up, &["commit", "-qm", "one"]);
        git_in(tmp.path(), &["clone", "-q", "up", "web"]);
        let web = tmp.path().join("web");
        let before = git_in(&web, &["rev-parse", "HEAD"]);
        put(&web, ".env", "SECRET=1");
        put(&web, "uploads/photo.jpg", "photo");
        put(&web, "config.js", "changed on the server");

        put(&up, "app.js", "two");
        put(&up, "package-lock.json", "lock 2");
        put(&up, "migrations/002.sql", "alter");
        std::fs::remove_file(up.join("old.txt")).unwrap();
        git_in(&up, &["add", "-A"]);
        git_in(&up, &["commit", "-qm", "two"]);
        git_in(&web, &["pull", "-q", "--ff-only"]);
        (tmp, web, before)
    }

    #[tokio::test]
    async fn a_rolled_back_checkout_is_on_the_old_commit_and_keeps_what_is_not_in_git() {
        use super::{head_commit, roll_back, Rollback};
        let (_tmp, web, before) = updated_checkout();
        let (_db, task) = log_task();
        let dir = web.to_str().unwrap();
        put(&web, "package-lock.json", "rewritten by the install");

        assert_eq!(roll_back(dir, Some(&before), &task).await, Rollback::PutBack);
        assert_eq!(head_commit(dir).await.as_deref(), Some(before.as_str()));
        assert_eq!(text(&web, "app.js"), "one");
        assert_eq!(text(&web, "package-lock.json"), "lock 1");
        assert_eq!(text(&web, "old.txt"), "only in one");
        assert!(!web.join("migrations").exists());
        assert_eq!(text(&web, ".env"), "SECRET=1");
        assert_eq!(text(&web, "uploads/photo.jpg"), "photo");
        assert_eq!(text(&web, "config.js"), "changed on the server");
        assert_eq!(git_in(&web, &["rev-list", "--count", "HEAD..@{u}"]), "1", "the update is still offered");
        assert_eq!(git_in(&web, &["symbolic-ref", "--short", "HEAD"]), "main");

        git_in(&web, &["pull", "-q", "--ff-only"]);
        assert_eq!(text(&web, "app.js"), "two");
        task.finish(true);
    }

    #[tokio::test]
    async fn a_checkout_that_did_not_move_is_left_alone() {
        use super::{roll_back, Rollback};
        let (_tmp, web, _) = updated_checkout();
        let (_db, task) = log_task();
        let dir = web.to_str().unwrap();
        put(&web, "app.js", "edited");
        let now = git_in(&web, &["rev-parse", "HEAD"]);
        assert_eq!(roll_back(dir, Some(&now), &task).await, Rollback::Unmoved);
        assert_eq!(roll_back(dir, None, &task).await, Rollback::Unmoved);
        assert_eq!(text(&web, "app.js"), "edited");
        task.finish(true);
    }

    #[tokio::test]
    async fn a_rollback_never_overwrites_a_file_git_does_not_hold() {
        use super::{roll_back, Rollback};
        let (_tmp, web, before) = updated_checkout();
        let (_db, task) = log_task();
        let dir = web.to_str().unwrap();
        let after = git_in(&web, &["rev-parse", "HEAD"]);
        put(&web, "old.txt", "written since");
        assert_eq!(roll_back(dir, Some(&before), &task).await, Rollback::Stuck);
        assert_eq!(text(&web, "old.txt"), "written since");
        assert_eq!(git_in(&web, &["rev-parse", "HEAD"]), after);
        assert_eq!(text(&web, "app.js"), "two");

        let missing = "0".repeat(40);
        assert_eq!(roll_back(dir, Some(&missing), &task).await, Rollback::Stuck);
        assert_eq!(text(&web, "app.js"), "two");
        task.finish(true);
    }

    #[test]
    fn only_a_full_commit_id_is_a_commit() {
        use super::{is_commit, short_commit};
        assert!(is_commit(&"a1".repeat(20)));
        assert!(!is_commit("main") && !is_commit("--hard") && !is_commit(&"g".repeat(40)));
        assert_eq!(short_commit("0123456789"), "0123456");
    }
}
