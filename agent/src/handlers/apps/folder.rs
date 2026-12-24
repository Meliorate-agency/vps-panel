use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic::Dir;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{lchown, symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) const APPS_HOME: &str = "/var/lib/vps-panel-apps";
const HOME_FOLDERS: &[&str] = &[".npm", ".cache", ".config"];
const COPIED_SETTINGS: &str = ".gitconfig";
const SETTINGS_MAX: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct PinnedDir {
    dir: Arc<Dir>,
    shown: PathBuf,
    id: (u64, u64),
}

impl PinnedDir {
    pub(crate) fn open(path: &Path) -> AgentResult<Self> {
        let dir = Dir::open(path)?;
        let st = dir.stat(OsStr::new("."))?;
        Ok(PinnedDir {
            dir: Arc::new(dir),
            shown: path.to_path_buf(),
            id: (st.st_dev, st.st_ino),
        })
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.dir.child(OsStr::new(name))
    }

    pub(crate) fn still_in_place(&self) -> bool {
        PinnedDir::open(&self.shown).is_ok_and(|now| now.id == self.id)
    }

    pub(crate) async fn give_to(&self, uid: u32, gid: u32) {
        let inside = self.join(".");
        let owner = format!("{uid}:{gid}");
        let _ = exec::run("chown", [OsStr::new("-hR"), OsStr::new(&owner), inside.as_os_str()]).await;
    }
}

pub(crate) fn put_in_place(saved: &Path, live: &Path) -> io::Result<()> {
    match std::fs::rename(saved, live) {
        Err(e) if e.raw_os_error() == Some(nix::libc::EXDEV) => {
            let copied = std::process::Command::new("cp").args(["-a", "-T", "--"]).arg(saved).arg(live).status()?;
            if !copied.success() {
                return Err(io::Error::other("copying it back failed"));
            }
            std::fs::remove_dir_all(saved)
        }
        moved => moved,
    }
}

pub(crate) async fn remove_folder(path: &Path) -> AgentResult<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(AgentError::Invalid(format!("{} cannot be removed", path.display())));
    };
    let parent = Dir::open(parent)?;
    tokio::fs::remove_dir_all(parent.child(name)).await.map_err(AgentError::Io)
}

pub(crate) fn read_plain_file(path: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let dir = Dir::open(path.parent()?).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(dir.child(path.file_name()?))
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let mut body = Vec::new();
    file.take(max).read_to_end(&mut body).ok()?;
    Some(body)
}

pub(crate) fn home_for(home: &str) -> String {
    if home.trim_end_matches('/') == super::APPS_BASE_DIR && Path::new(APPS_HOME).is_dir() {
        return APPS_HOME.to_string();
    }
    home.to_string()
}

pub(crate) fn owner_of_new_app_folder(parent: &Dir) -> Option<(u32, u32)> {
    let here = std::fs::read_link(parent.path()).ok()?;
    if here != std::fs::canonicalize(super::APPS_BASE_DIR).ok()? {
        return None;
    }
    let user = nix::unistd::User::from_name("apps").ok().flatten()?;
    Some((user.uid.as_raw(), user.gid.as_raw()))
}

pub(crate) async fn protect_apps_root() {
    let Some(user) = nix::unistd::User::from_name("apps").ok().flatten() else {
        return;
    };
    let (uid, gid) = (user.uid.as_raw(), user.gid.as_raw());
    if uid == 0 || !nix::unistd::geteuid().is_root() || !Path::new(super::APPS_BASE_DIR).is_dir() {
        return;
    }
    let done = tokio::task::spawn_blocking(move || {
        protect_root(Path::new(super::APPS_BASE_DIR), Path::new(APPS_HOME), uid, gid)
    })
    .await
    .unwrap_or_else(|e| Err(AgentError::Other(anyhow::anyhow!("{e}"))));
    if let Err(e) = done {
        tracing::warn!(error = %e, "could not make {} root's own", super::APPS_BASE_DIR);
    }
}

fn protect_root(base: &Path, home: &Path, uid: u32, gid: u32) -> AgentResult<()> {
    let dir = Dir::open(base)?;
    make_home_folders(&dir, uid, gid).map_err(AgentError::Io)?;
    if !home.is_dir() {
        make_home(base, home, uid, gid)?;
    }
    let itself = dir.child(OsStr::new("."));
    let meta = std::fs::metadata(&itself).map_err(AgentError::Io)?;
    let mode = meta.mode() & 0o7777;
    let wanted = (mode | 0o050) & !0o022;
    if meta.uid() == 0 && meta.gid() == gid && mode == wanted {
        return Ok(());
    }
    dir.chown(OsStr::new("."), 0, gid)?;
    std::fs::set_permissions(&itself, std::fs::Permissions::from_mode(wanted)).map_err(AgentError::Io)?;
    tracing::info!("the apps folder belongs to root now; each app keeps its own folder");
    Ok(())
}

fn make_home_folders(base: &Dir, uid: u32, gid: u32) -> io::Result<()> {
    for name in HOME_FOLDERS {
        let folder = base.child(OsStr::new(name));
        match std::fs::DirBuilder::new().mode(0o755).create(&folder) {
            Ok(()) => lchown(&folder, Some(uid), Some(gid))?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn make_home(base: &Path, home: &Path, uid: u32, gid: u32) -> AgentResult<()> {
    let mut half = home.as_os_str().to_os_string();
    half.push(".new");
    let half = PathBuf::from(half);
    let settings = read_plain_file(&base.join(COPIED_SETTINGS), SETTINGS_MAX);
    let dir = Dir::open(base)?;
    let made = || -> io::Result<()> {
        match std::fs::remove_dir_all(&half) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::DirBuilder::new().mode(0o700).create(&half)?;
        for entry in std::fs::read_dir(dir.child(OsStr::new(".")))? {
            let name = entry?.file_name();
            if name.as_bytes().starts_with(b".") && name != COPIED_SETTINGS {
                symlink(base.join(&name), half.join(&name))?;
            }
        }
        if let Some(body) = &settings {
            let copy = half.join(COPIED_SETTINGS);
            std::fs::write(&copy, body)?;
            lchown(&copy, Some(uid), Some(gid))?;
        }
        std::fs::set_permissions(&half, std::fs::Permissions::from_mode(0o750))?;
        lchown(&half, Some(uid), Some(gid))?;
        std::fs::rename(&half, home)
    };
    made().map_err(AgentError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SOMEONE: u32 = 65534;

    fn as_root() -> bool {
        nix::unistd::geteuid().is_root()
    }

    #[tokio::test]
    async fn a_folder_is_only_reached_through_links_root_made() {
        if !as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("file"), "x").unwrap();
        let (own, theirs) = (dir.path().join("own"), dir.path().join("theirs"));
        symlink(&real, &own).unwrap();
        symlink(&real, &theirs).unwrap();
        lchown(&theirs, Some(SOMEONE), Some(SOMEONE)).unwrap();

        assert!(PinnedDir::open(&own).is_ok());
        assert!(PinnedDir::open(&theirs).is_err());
        assert!(PinnedDir::open(&dir.path().join("missing")).is_err());
        assert!(read_plain_file(&theirs.join("file"), 10).is_none());
        assert_eq!(read_plain_file(&own.join("file"), 10).as_deref(), Some(&b"x"[..]));

        let app = dir.path().join("app");
        fs::create_dir(&app).unwrap();
        symlink(&real, app.join("link")).unwrap();
        let pinned = PinnedDir::open(&app).unwrap();
        fs::rename(&app, dir.path().join("moved")).unwrap();
        symlink(&real, &app).unwrap();
        assert!(!pinned.still_in_place());
        pinned.give_to(SOMEONE, SOMEONE).await;
        assert_eq!(fs::metadata(dir.path().join("moved")).unwrap().uid(), SOMEONE);
        assert_eq!(fs::metadata(&real).unwrap().uid(), 0);
        assert_eq!(fs::metadata(real.join("file")).unwrap().uid(), 0);
    }

    #[test]
    fn the_apps_folder_becomes_root_s_and_the_apps_user_keeps_a_home() {
        if !as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (base, home) = (dir.path().join("apps"), dir.path().join("home"));
        for folder in [base.clone(), base.join("shop"), base.join(".npm")] {
            fs::create_dir(&folder).unwrap();
            lchown(&folder, Some(SOMEONE), Some(SOMEONE)).unwrap();
        }
        fs::set_permissions(&base, fs::Permissions::from_mode(0o770)).unwrap();
        fs::write(base.join(".gitconfig"), "[safe]\n").unwrap();

        for _ in 0..2 {
            protect_root(&base, &home, SOMEONE, SOMEONE).unwrap();
            let meta = fs::metadata(&base).unwrap();
            assert_eq!((meta.uid(), meta.gid(), meta.mode() & 0o777), (0, SOMEONE, 0o750));
            assert_eq!(fs::metadata(base.join("shop")).unwrap().uid(), SOMEONE);
        }
        assert_eq!(fs::metadata(&home).unwrap().uid(), SOMEONE);
        assert_eq!(fs::read_to_string(home.join(".gitconfig")).unwrap(), "[safe]\n");
        assert_eq!(fs::metadata(home.join(".gitconfig")).unwrap().uid(), SOMEONE);
        for folder in HOME_FOLDERS {
            assert_eq!(fs::metadata(home.join(folder)).unwrap().uid(), SOMEONE, "{folder}");
            assert_eq!(fs::read_link(home.join(folder)).unwrap(), base.join(folder));
        }
        assert!(!home.join("shop").exists());

        fs::write(home.join("later"), "kept").unwrap();
        lchown(&base, Some(SOMEONE), Some(SOMEONE)).unwrap();
        protect_root(&base, &home, SOMEONE, SOMEONE).unwrap();
        assert_eq!(fs::metadata(&base).unwrap().uid(), 0);
        assert_eq!(fs::read_to_string(home.join("later")).unwrap(), "kept");

        for folder in [".npm", ".cache"] {
            fs::remove_dir(base.join(folder)).unwrap();
        }
        protect_root(&base, &home, SOMEONE, SOMEONE).unwrap();
        for folder in HOME_FOLDERS {
            let meta = fs::metadata(home.join(folder)).unwrap();
            assert_eq!((meta.uid(), meta.mode() & 0o777), (SOMEONE, 0o755), "{folder}");
        }
    }

    #[tokio::test]
    async fn removing_a_folder_never_removes_what_a_link_points_at() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("file"), "x").unwrap();
        symlink(&real, dir.path().join("app")).unwrap();
        remove_folder(&dir.path().join("app")).await.unwrap();
        assert!(real.join("file").exists());
        remove_folder(&real).await.unwrap();
        assert!(!real.exists());
    }
}
