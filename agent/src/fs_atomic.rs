use crate::error::{AgentError, AgentResult};
use std::path::Path;

#[cfg(target_os = "linux")]
pub use anchored::Dir;

pub const USER_FILE_MAX: u64 = 1024 * 1024;

#[cfg(target_os = "linux")]
mod anchored {
    use super::blocking;
    use crate::error::{AgentError, AgentResult};
    use nix::fcntl::{openat, readlinkat, renameat, AtFlags, OFlag};
    use nix::sys::stat::{fstat, mkdirat, FileStat, Mode, SFlag};
    use nix::unistd::{fchownat, unlinkat, Gid, Uid, UnlinkatFlags};
    use std::collections::VecDeque;
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Component, Path, PathBuf};

    const MAX_LINKS: usize = 40;

    #[derive(Clone, Copy)]
    pub enum Create {
        No,
        Default,
        Mode(u32),
    }

    #[derive(Debug)]
    pub struct Dir(OwnedFd);

    fn io(e: nix::Error) -> AgentError {
        AgentError::Io(e.into())
    }

    fn open_at(dir: Option<RawFd>, name: &OsStr, flags: OFlag, mode: u32) -> nix::Result<OwnedFd> {
        let fd = openat(dir, name, flags | OFlag::O_CLOEXEC, Mode::from_bits_truncate(mode))?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn kind(st: &FileStat) -> SFlag {
        SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT
    }

    fn look(dir: Option<RawFd>, name: &OsStr) -> nix::Result<(OwnedFd, FileStat)> {
        let fd = open_at(dir, name, OFlag::O_PATH | OFlag::O_NOFOLLOW, 0)?;
        let st = fstat(fd.as_raw_fd())?;
        Ok((fd, st))
    }

    fn trusted_target(link: &OwnedFd, st: &FileStat, shown: &Path) -> AgentResult<PathBuf> {
        if st.st_uid != 0 {
            return Err(AgentError::Invalid(format!(
                "refusing to follow {}: it is a symlink owned by uid {}",
                shown.display(),
                st.st_uid
            )));
        }
        readlinkat(Some(link.as_raw_fd()), "").map(PathBuf::from).map_err(io)
    }

    fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> + '_ {
        path.components()
            .filter(|c| !matches!(c, Component::CurDir | Component::Prefix(_)))
            .map(|c| c.as_os_str().to_os_string())
    }

    impl Dir {
        pub fn open(path: &Path) -> AgentResult<Dir> {
            Dir::walk(path, Create::No)
        }

        pub fn walk(path: &Path, create: Create) -> AgentResult<Dir> {
            let dir_flags = OFlag::O_PATH | OFlag::O_DIRECTORY;
            let mut cur = open_at(None, OsStr::new("."), dir_flags, 0).map_err(io)?;
            let mut shown = PathBuf::new();
            let mut todo: VecDeque<OsString> = parts(path).collect();
            let mut links = 0;
            while let Some(name) = todo.pop_front() {
                if name == "/" || name == ".." {
                    cur = open_at(Some(cur.as_raw_fd()), &name, dir_flags, 0).map_err(io)?;
                    shown.push(&name);
                    continue;
                }
                shown.push(&name);
                let (fd, st) = match look(Some(cur.as_raw_fd()), &name) {
                    Err(nix::Error::ENOENT) if !matches!(create, Create::No) => {
                        make_dir(&cur, &name, create)?
                    }
                    other => other.map_err(io)?,
                };
                match kind(&st) {
                    SFlag::S_IFDIR => cur = fd,
                    SFlag::S_IFLNK => {
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(io(nix::Error::ELOOP));
                        }
                        let target = trusted_target(&fd, &st, &shown)?;
                        shown.pop();
                        for part in parts(&target).rev() {
                            todo.push_front(part);
                        }
                    }
                    _ => return Err(io(nix::Error::ENOTDIR)),
                }
            }
            Ok(Dir(cur))
        }

        fn raw(&self) -> Option<RawFd> {
            Some(self.0.as_raw_fd())
        }

        pub fn path(&self) -> PathBuf {
            format!("/proc/{}/fd/{}", std::process::id(), self.0.as_raw_fd()).into()
        }

        pub fn child(&self, name: &OsStr) -> PathBuf {
            self.path().join(name)
        }

        pub fn stat(&self, name: &OsStr) -> AgentResult<FileStat> {
            look(self.raw(), name).map(|(_, st)| st).map_err(io)
        }

        pub fn owner(&self) -> AgentResult<(u32, u32)> {
            fstat(self.0.as_raw_fd()).map(|st| (st.st_uid, st.st_gid)).map_err(io)
        }

        pub fn has(&self, name: &OsStr) -> AgentResult<bool> {
            match look(self.raw(), name) {
                Ok(_) => Ok(true),
                Err(nix::Error::ENOENT) => Ok(false),
                Err(e) => Err(io(e)),
            }
        }

        fn open_file(&self, name: &OsStr, flags: OFlag, mode: u32) -> AgentResult<File> {
            let flags = flags | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
            open_at(self.raw(), name, flags, mode).map(File::from).map_err(io)
        }

        pub fn read_file(&self, name: &OsStr) -> AgentResult<File> {
            let not_regular = || AgentError::Invalid("path does not name a regular file".into());
            let (_, st) = look(self.raw(), name).map_err(io)?;
            if kind(&st) != SFlag::S_IFREG {
                return Err(not_regular());
            }
            let file = self.open_file(name, OFlag::O_RDONLY, 0)?;
            if !file.metadata().map_err(AgentError::Io)?.is_file() {
                return Err(not_regular());
            }
            Ok(file)
        }

        pub fn create_file(&self, name: &OsStr) -> AgentResult<File> {
            self.open_file(name, OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL, 0o600)
        }

        pub fn make_dir(&self, name: &OsStr, mode: u32) -> AgentResult<()> {
            mkdirat(self.raw(), name, Mode::from_bits_truncate(0o700)).map_err(io)?;
            set_dir_mode(self.raw(), name, mode)
        }

        pub fn chmod(&self, name: &OsStr, mode: u32) -> AgentResult<()> {
            self.open_file(name, OFlag::O_RDONLY, 0)?
                .set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(AgentError::Io)
        }

        pub fn chown(&self, name: &OsStr, uid: u32, gid: u32) -> AgentResult<()> {
            fchownat(
                self.raw(),
                name,
                Some(Uid::from_raw(uid)),
                Some(Gid::from_raw(gid)),
                AtFlags::AT_SYMLINK_NOFOLLOW,
            )
            .map_err(io)
        }

        pub fn rename(&self, name: &OsStr, to: &Dir, new: &OsStr) -> std::io::Result<()> {
            renameat(self.raw(), name, to.raw(), new).map_err(Into::into)
        }

        pub fn remove_file(&self, name: &OsStr) -> std::io::Result<()> {
            unlinkat(self.raw(), name, UnlinkatFlags::NoRemoveDir).map_err(Into::into)
        }
    }

    fn set_dir_mode(parent: Option<RawFd>, name: &OsStr, mode: u32) -> AgentResult<()> {
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW;
        File::from(open_at(parent, name, flags, 0).map_err(io)?)
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(AgentError::Io)
    }

    fn make_dir(parent: &OwnedFd, name: &OsStr, create: Create) -> AgentResult<(OwnedFd, FileStat)> {
        let fd = Some(parent.as_raw_fd());
        let mode = match create {
            Create::Mode(_) => 0o700,
            _ => 0o777,
        };
        match mkdirat(fd, name, Mode::from_bits_truncate(mode)) {
            Ok(()) => {
                if let Create::Mode(mode) = create {
                    set_dir_mode(fd, name, mode)?;
                }
            }
            Err(nix::Error::EEXIST) => {}
            Err(e) => return Err(io(e)),
        }
        look(fd, name).map_err(io)
    }

    pub fn parent_and_name(path: &Path) -> AgentResult<(&Path, &OsStr)> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Ok((parent, name)),
            _ => Err(AgentError::Invalid(format!("path has no parent: {}", path.display()))),
        }
    }

    pub fn write(path: &Path, content: &[u8], mode: u32) -> AgentResult<()> {
        let (parent, name) = parent_and_name(path)?;
        let dir = Dir::walk(parent, Create::Default)?;
        let tmp = OsString::from(format!(
            ".vps-panel.{}.{}.{}.tmp",
            name.to_string_lossy(),
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..12],
        ));
        let mut f = dir.create_file(&tmp)?;
        let result = f
            .write_all(content)
            .and_then(|()| f.set_permissions(std::fs::Permissions::from_mode(mode)))
            .and_then(|()| f.sync_all())
            .and_then(|()| dir.rename(&tmp, &dir, name))
            .map_err(AgentError::Io);
        if result.is_err() {
            let _ = dir.remove_file(&tmp);
        }
        result
    }

    pub async fn read_user_file(path: &Path) -> AgentResult<Option<Vec<u8>>> {
        let path = path.to_path_buf();
        blocking(move || read_for(&path)).await
    }

    fn read_for(path: &Path) -> AgentResult<Option<Vec<u8>>> {
        let mut at = path.to_path_buf();
        for _ in 0..MAX_LINKS {
            let (parent, name) = parent_and_name(&at)?;
            let dir = match Dir::open(parent) {
                Err(AgentError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                other => other?,
            };
            let (fd, st) = match look(dir.raw(), name) {
                Err(nix::Error::ENOENT) => return Ok(None),
                other => other.map_err(io)?,
            };
            if kind(&st) == SFlag::S_IFLNK {
                let target = trusted_target(&fd, &st, &at)?;
                at = parent.join(target);
                continue;
            }
            let refuse = |why: &str| Err(AgentError::Invalid(format!("{} {why}", path.display())));
            if kind(&st) != SFlag::S_IFREG {
                return refuse("is not a regular file");
            }
            let file = dir.read_file(name)?;
            let st = fstat(file.as_raw_fd()).map_err(io)?;
            if st.st_nlink > 1 && st.st_uid != dir.owner()?.0 {
                return refuse("is also the file of another account");
            }
            let mut body = Vec::new();
            file.take(super::USER_FILE_MAX + 1).read_to_end(&mut body).map_err(AgentError::Io)?;
            if body.len() as u64 > super::USER_FILE_MAX {
                return refuse("is too large");
            }
            return Ok(Some(body));
        }
        Err(io(nix::Error::ELOOP))
    }
}

#[cfg(target_os = "linux")]
pub use anchored::read_user_file;

pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> AgentResult<T> + Send + 'static,
) -> AgentResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("file task: {e}")))?
}

#[cfg(target_os = "linux")]
pub async fn write(path: &Path, content: &[u8], mode: u32) -> AgentResult<()> {
    let (path, content) = (path.to_path_buf(), content.to_vec());
    blocking(move || anchored::write(&path, &content, mode)).await
}

#[cfg(target_os = "linux")]
pub async fn chmod(path: &Path, mode: u32) -> AgentResult<()> {
    let owned = path.to_path_buf();
    blocking(move || {
        let (parent, name) = anchored::parent_and_name(&owned)?;
        match Dir::open(parent)?.chmod(name, mode) {
            Err(AgentError::Io(e)) if e.raw_os_error() == Some(nix::libc::ELOOP) => {
                Err(AgentError::Invalid(format!(
                    "refusing to chmod {}: it is a symlink",
                    owned.display()
                )))
            }
            other => other,
        }
    })
    .await
}

#[cfg(target_os = "linux")]
pub fn chown_blocking(path: &Path, uid: u32, gid: u32) -> AgentResult<()> {
    let (parent, name) = anchored::parent_and_name(path)?;
    Dir::open(parent)?.chown(name, uid, gid)
}

#[cfg(target_os = "linux")]
pub async fn ensure_dir(path: &Path, mode: u32) -> AgentResult<()> {
    let path = path.to_path_buf();
    blocking(move || Dir::walk(&path, anchored::Create::Mode(mode)).map(|_| ())).await
}

#[cfg(target_os = "linux")]
pub async fn remove_if_exists(path: &Path) -> AgentResult<()> {
    let path = path.to_path_buf();
    blocking(move || {
        let (parent, name) = anchored::parent_and_name(&path)?;
        let removed = Dir::open(parent)
            .and_then(|dir| dir.remove_file(name).map_err(AgentError::Io));
        match removed {
            Err(AgentError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    })
    .await
}

#[cfg(not(target_os = "linux"))]
mod elsewhere {
    use crate::error::{AgentError, AgentResult};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use tokio::fs;

    pub struct Dir(PathBuf);

    impl Dir {
        pub fn open(path: &Path) -> AgentResult<Dir> {
            Ok(Dir(path.to_path_buf()))
        }

        pub fn path(&self) -> PathBuf {
            self.0.clone()
        }

        pub fn child(&self, name: &OsStr) -> PathBuf {
            self.0.join(name)
        }

        pub fn owner(&self) -> AgentResult<(u32, u32)> {
            Ok((0, 0))
        }

        pub fn has(&self, name: &OsStr) -> AgentResult<bool> {
            Ok(std::fs::symlink_metadata(self.child(name)).is_ok())
        }

        pub fn read_file(&self, name: &OsStr) -> AgentResult<File> {
            File::open(self.child(name)).map_err(AgentError::Io)
        }

        pub fn create_file(&self, name: &OsStr) -> AgentResult<File> {
            File::create_new(self.child(name)).map_err(AgentError::Io)
        }

        pub fn make_dir(&self, name: &OsStr, _mode: u32) -> AgentResult<()> {
            std::fs::create_dir(self.child(name)).map_err(AgentError::Io)
        }

        pub fn chmod(&self, _name: &OsStr, _mode: u32) -> AgentResult<()> {
            Ok(())
        }

        pub fn chown(&self, _name: &OsStr, _uid: u32, _gid: u32) -> AgentResult<()> {
            Ok(())
        }

        pub fn rename(&self, name: &OsStr, to: &Dir, new: &OsStr) -> std::io::Result<()> {
            std::fs::rename(self.child(name), to.child(new))
        }

        pub fn remove_file(&self, name: &OsStr) -> std::io::Result<()> {
            std::fs::remove_file(self.child(name))
        }
    }

    pub async fn read_user_file(path: &Path) -> AgentResult<Option<Vec<u8>>> {
        match fs::read(path).await {
            Ok(body) => Ok(Some(body)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AgentError::Io(e)),
        }
    }

    pub async fn write(path: &Path, content: &[u8], _mode: u32) -> AgentResult<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await.map_err(AgentError::Io)?;
        }
        fs::write(path, content).await.map_err(AgentError::Io)
    }

    pub async fn chmod(_path: &Path, _mode: u32) -> AgentResult<()> {
        Ok(())
    }

    pub fn chown_blocking(_path: &Path, _uid: u32, _gid: u32) -> AgentResult<()> {
        Ok(())
    }

    pub async fn ensure_dir(path: &Path, _mode: u32) -> AgentResult<()> {
        fs::create_dir_all(path).await.map_err(AgentError::Io)
    }

    pub async fn remove_if_exists(path: &Path) -> AgentResult<()> {
        match fs::remove_file(path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(AgentError::Io(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub use elsewhere::*;

#[cfg(all(test, unix))]
mod tests {
    use super::{chmod, chown_blocking, ensure_dir, read_user_file, write, Dir, USER_FILE_MAX};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fs-atomic-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn as_root() -> bool {
        nix::unistd::getuid().is_root()
    }

    #[tokio::test]
    async fn refuses_a_user_owned_symlink_in_the_parent_chain() {
        if as_root() {
            return;
        }
        let dir = scratch("chain");
        let real = dir.join("real");
        std::fs::create_dir(&real).unwrap();
        symlink(&real, dir.join("link")).unwrap();

        assert!(Dir::open(&dir.join("real")).is_ok());
        assert!(Dir::open(&dir.join("link")).is_err());
        assert!(write(&dir.join("link/file"), b"x", 0o600).await.is_err());
        assert!(!real.join("file").exists());
        assert!(write(&dir.join("real/file"), b"x", 0o600).await.is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn write_replaces_a_symlink_target_instead_of_following_it() {
        let dir = scratch("target");
        let victim = dir.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        symlink(&victim, dir.join("out")).unwrap();
        write(&dir.join("out"), b"new", 0o644).await.unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(!std::fs::symlink_metadata(dir.join("out")).unwrap().file_type().is_symlink());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn chmod_refuses_symlinks_and_sets_modes() {
        let dir = scratch("chmod");
        let file = dir.join("file");
        std::fs::write(&file, b"x").unwrap();
        symlink(&file, dir.join("link")).unwrap();
        assert!(chmod(&dir.join("link"), 0o777).await.is_err());
        chmod(&file, 0o640).await.unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn link_of(uid: u32, target: &std::path::Path, link: &std::path::Path) {
        symlink(target, link).unwrap();
        std::os::unix::fs::lchown(link, Some(uid), Some(uid)).unwrap();
    }

    #[tokio::test]
    async fn an_opened_folder_stays_the_same_when_its_path_is_swapped() {
        let dir = scratch("anchor");
        let ours = dir.join("ours");
        let other = dir.join("other");
        std::fs::create_dir(&ours).unwrap();
        std::fs::create_dir(&other).unwrap();
        let open = Dir::open(&ours).unwrap();
        std::fs::rename(&ours, dir.join("moved")).unwrap();
        symlink(&other, &ours).unwrap();

        open.create_file("new".as_ref()).unwrap();
        open.make_dir("sub".as_ref(), 0o700).unwrap();
        open.rename("new".as_ref(), &open, "kept".as_ref()).unwrap();
        assert!(dir.join("moved/kept").exists() && dir.join("moved/sub").is_dir());
        assert!(open.has("kept".as_ref()).unwrap() && !open.has("new".as_ref()).unwrap());
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn folders_behind_a_users_symlink_are_refused_and_behind_roots_followed() {
        if !as_root() {
            return;
        }
        let dir = scratch("owners");
        let real = dir.join("real");
        std::fs::create_dir(&real).unwrap();
        link_of(1000, &real, &dir.join("theirs"));
        link_of(0, std::path::Path::new("real"), &dir.join("roots"));

        for refused in [
            write(&dir.join("theirs/file"), b"x", 0o600).await,
            ensure_dir(&dir.join("theirs/sub"), 0o700).await,
            ensure_dir(&dir.join("theirs"), 0o700).await,
            chmod(&dir.join("theirs/file"), 0o777).await,
            chown_blocking(&dir.join("theirs/file"), 0, 0),
        ] {
            assert!(refused.unwrap_err().to_string().contains("symlink owned by uid 1000"));
        }
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);

        write(&dir.join("roots/file"), b"x", 0o640).await.unwrap();
        ensure_dir(&dir.join("roots/a/b"), 0o750).await.unwrap();
        for (path, mode) in [("file", 0o640), ("a", 0o750), ("a/b", 0o750)] {
            let got = std::fs::metadata(real.join(path)).unwrap().permissions().mode() & 0o777;
            assert_eq!(got, mode, "{path}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn only_a_plain_file_of_moderate_size_is_read() {
        let dir = scratch("read");
        std::fs::write(dir.join("plain"), b"body").unwrap();
        assert_eq!(read_user_file(&dir.join("plain")).await.unwrap().as_deref(), Some(&b"body"[..]));
        assert_eq!(read_user_file(&dir.join("missing")).await.unwrap(), None);
        assert_eq!(read_user_file(&dir.join("no/folder")).await.unwrap(), None);

        nix::unistd::mkfifo(&dir.join("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let big = std::fs::File::create(dir.join("big")).unwrap();
        big.set_len(USER_FILE_MAX + 1).unwrap();
        for name in ["pipe", "big", ""] {
            assert!(read_user_file(&dir.join(name)).await.is_err(), "{name}");
        }
        if as_root() {
            link_of(1000, &dir.join("plain"), &dir.join("theirs"));
            link_of(0, std::path::Path::new("plain"), &dir.join("roots"));
            assert!(read_user_file(&dir.join("theirs")).await.is_err());
            assert!(read_user_file(&dir.join("roots")).await.unwrap().is_some());
            std::fs::hard_link(dir.join("plain"), dir.join("shared")).unwrap();
            assert!(read_user_file(&dir.join("shared")).await.unwrap().is_some());
            std::os::unix::fs::chown(&dir, Some(1000), Some(1000)).unwrap();
            assert!(read_user_file(&dir.join("shared")).await.is_err());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
