use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic::{self, Dir};
use crate::ipc::OkResponse;
use axum::{
    extract::{Path as AxPath, Query},
    Json,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use tokio::fs;
use uuid::Uuid;

pub struct RootDef {
    pub id: &'static str,
    pub label: &'static str,
    pub path: &'static str,
    pub description: &'static str,
    pub writable: bool,
}

pub const ROOTS: &[RootDef] = &[
    RootDef {
        id: "apps",
        label: "Apps",
        path: "/srv/apps",
        description: "Source trees of every deployed app.",
        writable: true,
    },
    RootDef {
        id: "drive",
        label: "Drive",
        path: DRIVE_DIR,
        description: "Your files. Nothing here is read or touched by the panel.",
        writable: true,
    },
    RootDef {
        id: "www",
        label: "Web root",
        path: "/var/www",
        description: "Document roots for folder-mode sites.",
        writable: true,
    },
    RootDef {
        id: "home",
        label: "Home directories",
        path: "/home",
        description: "Home folders of the Linux users you created.",
        writable: true,
    },
    RootDef {
        id: "backups",
        label: "Backups",
        path: "/var/backups",
        description: "Archives and dumps written by backup jobs.",
        writable: true,
    },
    RootDef {
        id: "logs",
        label: "Logs",
        path: "/var/log",
        description: "System and service logs. Browse-only.",
        writable: false,
    },
    RootDef {
        id: "nginx",
        label: "Nginx config",
        path: "/etc/nginx",
        description: "vhosts and server config. Browse-only — edit these from Domains so nginx -t still runs.",
        writable: false,
    },
    RootDef {
        id: "fs",
        label: "Whole filesystem",
        path: "/",
        description: "Everything. Critical system paths stay locked.",
        writable: true,
    },
];

const PROTECTED: &[&str] = &[
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/boot",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/usr",
    "/etc/vps-panel",
    "/var/lib/vps-panel",
    "/var/backups/vps-panel-db-dumps",
    "/var/backups/vps-panel-snapshots",
    "/etc/shadow",
    "/etc/gshadow",
    "/etc/passwd",
    "/etc/group",
    "/etc/sudoers",
    "/etc/sudoers.d",
    "/etc/ssh",
    "/etc/ssl/private",
    "/etc/letsencrypt",
    "/root/.ssh",
];

const KEPT_DIRS: &[&str] = &[
    "/opt/vps-panel",
    crate::nginx_template::ACME_WEBROOT,
    "/var/lib/mysql",
    "/var/lib/postgresql",
    "/var/lib/docker",
    "/var/vmail",
    "/etc/postfix",
    "/etc/dovecot",
    "/etc/powerdns",
    "/var/lib/rspamd",
    "/var/spool/postfix",
];

pub const DRIVE_DIR: &str = "/srv/drive";

const TRASH_DIR: &str = "/var/lib/vps-panel/trash";

const MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;

const MAX_UPLOAD_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const TRASH_RETENTION_DAYS: i64 = 30;
const MAX_ENTRIES: usize = 5000;

fn find_root(id: &str) -> AgentResult<&'static RootDef> {
    ROOTS
        .iter()
        .find(|r| r.id == id)
        .ok_or_else(|| AgentError::Invalid(format!("unknown root {id:?}")))
}

fn is_protected(p: &Path) -> bool {
    PROTECTED.iter().any(|prot| {
        let prot = Path::new(prot);
        p == prot || p.starts_with(prot)
    })
}

fn is_protected_ancestor(p: &Path) -> bool {
    PROTECTED
        .iter()
        .any(|prot| Path::new(prot).starts_with(p) && Path::new(prot) != p)
}

fn is_top_level(p: &Path) -> bool {
    p.components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count()
        <= 1
}

fn holds_kept_dir(p: &Path) -> bool {
    KEPT_DIRS
        .iter()
        .copied()
        .chain(ROOTS.iter().map(|r| r.path))
        .any(|kept| Path::new(kept).starts_with(p))
}

fn entry_locked(p: &Path) -> bool {
    is_protected(p) || is_protected_ancestor(p) || is_top_level(p) || holds_kept_dir(p)
}

fn guard_write(root: &RootDef, target: &Path) -> AgentResult<()> {
    guard_restore(root, target)?;
    if holds_kept_dir(target) {
        return Err(AgentError::Invalid(format!(
            "{} is a folder the server depends on: what is in it can be changed, \
             the folder itself cannot be renamed, moved or deleted",
            target.display()
        )));
    }
    Ok(())
}

fn guard_restore(root: &RootDef, target: &Path) -> AgentResult<()> {
    if !root.writable {
        return Err(AgentError::Invalid(format!(
            "the {} root is browse-only",
            root.label
        )));
    }
    if is_protected(target) || is_protected_ancestor(target) || is_top_level(target) {
        return Err(AgentError::Invalid(format!(
            "{} is a protected system path",
            target.display()
        )));
    }
    Ok(())
}

fn guard_write_into(root: &RootDef, dir: &Path) -> AgentResult<()> {
    if !root.writable {
        return Err(AgentError::Invalid(format!(
            "the {} root is browse-only",
            root.label
        )));
    }
    if is_protected(dir) {
        return Err(AgentError::Invalid(format!(
            "{} is a protected system path",
            dir.display()
        )));
    }
    if dir.parent().is_none() {
        return Err(AgentError::Invalid(
            "cannot create items directly in / — open one of the folders below it".into(),
        ));
    }
    Ok(())
}

fn guard_new_entry(root: &RootDef, dir: &Path, name: &std::ffi::OsStr) -> AgentResult<PathBuf> {
    guard_write_into(root, dir)?;
    let target = dir.join(name);
    guard_write(root, &target)?;
    Ok(target)
}

fn validate_name(name: &str) -> AgentResult<()> {
    if name.is_empty() {
        return Err(AgentError::Invalid("name must not be empty".into()));
    }
    if name == "." || name == ".." {
        return Err(AgentError::Invalid("name must not be `.` or `..`".into()));
    }
    if name.contains('/') || name.contains('\0') {
        return Err(AgentError::Invalid(
            "name must not contain `/` or a null byte".into(),
        ));
    }
    if name.trim() != name {
        return Err(AgentError::Invalid(
            "name must not start or end with whitespace".into(),
        ));
    }
    if name.len() > 255 {
        return Err(AgentError::Invalid("name must be 255 bytes or fewer".into()));
    }
    Ok(())
}

fn clean_rel(rel: &str) -> AgentResult<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(rel.trim_start_matches('/')).components() {
        match c {
            Component::Normal(s) => {
                if s.to_string_lossy().contains('\0') {
                    return Err(AgentError::Invalid("path contains a null byte".into()));
                }
                out.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(AgentError::Invalid("`..` is not allowed in a path".into()))
            }
            _ => return Err(AgentError::Invalid("path must be relative to the root".into())),
        }
    }
    Ok(out)
}

async fn resolve_dir(root: &RootDef, rel: &str) -> AgentResult<PathBuf> {
    let base = fs::canonicalize(root.path)
        .await
        .map_err(|_| AgentError::NotFound)?;
    let joined = base.join(clean_rel(rel)?);
    let canon = fs::canonicalize(&joined)
        .await
        .map_err(|_| AgentError::NotFound)?;
    if !canon.starts_with(&base) {
        return Err(AgentError::Invalid(
            "path resolves outside its root".into(),
        ));
    }
    let meta = fs::metadata(&canon).await.map_err(AgentError::Io)?;
    if !meta.is_dir() {
        return Err(AgentError::Invalid("path is not a directory".into()));
    }
    Ok(canon)
}

async fn resolve_leaf(root: &RootDef, rel: &str) -> AgentResult<PathBuf> {
    let cleaned = clean_rel(rel)?;
    let name = cleaned
        .file_name()
        .ok_or_else(|| AgentError::Invalid("path must name a file or folder".into()))?
        .to_owned();
    let parent_rel = cleaned
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_string_lossy()
        .into_owned();
    let parent = resolve_dir(root, &parent_rel).await?;
    Ok(parent.join(name))
}

pub(crate) async fn resolve_read_file(
    root_id: &str,
    rel: &str,
) -> AgentResult<(PathBuf, std::fs::Metadata)> {
    let root = find_root(root_id)?;
    let base = fs::canonicalize(root.path)
        .await
        .map_err(|_| AgentError::NotFound)?;
    let joined = base.join(clean_rel(rel)?);
    let canon = fs::canonicalize(&joined)
        .await
        .map_err(|_| AgentError::NotFound)?;
    if !canon.starts_with(&base) {
        return Err(AgentError::Invalid("path resolves outside its root".into()));
    }
    if is_protected(&canon) {
        return Err(AgentError::Invalid(format!(
            "{} is a protected system path",
            canon.display()
        )));
    }
    let meta = fs::metadata(&canon).await.map_err(|_| AgentError::NotFound)?;
    if !meta.is_file() {
        return Err(AgentError::Invalid("path does not name a regular file".into()));
    }
    Ok((canon, meta))
}

const EXDEV: i32 = 18;

async fn open_folder(path: &Path) -> AgentResult<Dir> {
    let path = path.to_path_buf();
    fs_atomic::blocking(move || Dir::open(&path)).await
}

struct Item {
    dir: Dir,
    name: OsString,
    shown: PathBuf,
}

impl Item {
    async fn at(path: &Path) -> AgentResult<Item> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(AgentError::Invalid("path must name a file or folder".into()));
        };
        Ok(Item {
            dir: open_folder(parent).await?,
            name: name.to_owned(),
            shown: path.to_path_buf(),
        })
    }

    fn exists(&self) -> AgentResult<bool> {
        self.dir.has(&self.name)
    }

    fn path(&self) -> PathBuf {
        self.dir.child(&self.name)
    }
}

async fn move_item(src: Item, dst: Item, into_trash: bool) -> AgentResult<()> {
    match src.dir.rename(&src.name, &dst.dir, &dst.name) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(EXDEV) => {
            if let Some(free) = available_bytes(&dst.dir.path()) {
                if into_trash {
                    check_fits_in_trash(&src.path(), &src.shown, free).await?;
                } else {
                    check_fits(&src.path(), &src.shown, free).await?;
                }
            }
            tokio::spawn(move_across(src, dst))
                .await
                .map_err(|e| AgentError::Other(anyhow::anyhow!("move task: {e}")))?
        }
        Err(e) => Err(AgentError::Io(e)),
    }
}

async fn move_across(src: Item, dst: Item) -> AgentResult<()> {
    remove_stale_parts(&dst.dir.path()).await;
    let part = OsString::from(format!("{}{}.tmp", move_part_prefix(), Uuid::new_v4()));
    let copy = dst.dir.child(&part);
    let copied = exec::run(
        "cp",
        [OsStr::new("-aT"), OsStr::new("--"), src.path().as_os_str(), copy.as_os_str()],
    )
    .await
    .map(|_| ())
    .and_then(|()| match dst.exists()? {
        true => Err(AgentError::Conflict(format!("{} already exists", dst.shown.display()))),
        false => dst.dir.rename(&part, &dst.dir, &dst.name).map_err(AgentError::Io),
    });
    if let Err(e) = copied {
        let _ = remove_tree(&copy).await;
        return Err(e);
    }
    remove_tree(&src.path()).await.map_err(|e| {
        AgentError::Conflict(format!(
            "{} was copied to {}, but the original could not be removed completely: {e}",
            src.shown.display(),
            dst.shown.display()
        ))
    })
}

async fn remove_tree(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path).await,
        Ok(_) => fs::remove_file(path).await,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn move_part_prefix() -> &'static str {
    static PREFIX: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("{MOVE_PART}{}.", Uuid::new_v4()));
    &PREFIX
}

const MOVE_PART: &str = ".vps-panel-move.";

fn is_abandoned_move(name: &str) -> bool {
    !name.starts_with(move_part_prefix())
        && name
            .strip_prefix(MOVE_PART)
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(run, id)| Uuid::parse_str(run).is_ok() && Uuid::parse_str(id).is_ok())
}

async fn size_up_to(path: &Path, room: u64) -> AgentResult<u64> {
    let tree = path.to_path_buf();
    fs_atomic::blocking(move || Ok(tree_bytes(&tree, room))).await
}

async fn check_fits(src: &Path, shown: &Path, free: u64) -> AgentResult<()> {
    let room = free.saturating_sub(MIN_FREE_BYTES);
    if size_up_to(src, room).await? > room {
        return Err(AgentError::Conflict(format!(
            "{} goes to another disk and does not fit there: that disk has {} MB free, and {} MB \
             must stay free. Free some space there first.",
            shown.display(),
            free / (1024 * 1024),
            MIN_FREE_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

async fn check_fits_in_trash(src: &Path, shown: &Path, free: u64) -> AgentResult<()> {
    let room = free.saturating_sub(MIN_FREE_BYTES);
    if size_up_to(src, room).await? > room {
        return Err(AgentError::Conflict(format!(
            "{} is on another disk than the trash and does not fit there: the trash is on the \
             system disk, which has {} MB free, and {} MB must stay free. Empty the trash or \
             free space on the system disk first, or delete it from the terminal.",
            shown.display(),
            free / (1024 * 1024),
            MIN_FREE_BYTES / (1024 * 1024)
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn tree_bytes(path: &Path, stop_above: u64) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let mut total = meta.blocks().saturating_mul(512);
    let mut dirs = Vec::new();
    if meta.is_dir() {
        dirs.push(path.to_path_buf());
    }
    while let Some(dir) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            total = total.saturating_add(meta.blocks().saturating_mul(512));
            if total > stop_above {
                return total;
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    total
}

#[cfg(not(unix))]
fn tree_bytes(_path: &Path, _stop_above: u64) -> u64 {
    0
}

#[derive(Serialize)]
pub struct RootRow {
    pub id: &'static str,
    pub label: &'static str,
    pub path: &'static str,
    pub description: &'static str,
    pub writable: bool,
    pub exists: bool,
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub size: u64,
    pub modified: Option<String>,
    pub mode: String,
    pub owner: String,
    pub group: String,
    pub link_target: Option<String>,
    pub link_is_dir: bool,
    pub locked: bool,
}

#[derive(Serialize)]
pub struct ListResponse {
    pub root: RootRow,
    pub path: String,
    pub abs_path: String,
    pub writable: bool,
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub root: String,
    #[serde(default)]
    pub path: String,
}

fn root_row(r: &'static RootDef, exists: bool) -> RootRow {
    RootRow {
        id: r.id,
        label: r.label,
        path: r.path,
        description: r.description,
        writable: r.writable,
        exists,
    }
}

pub async fn roots() -> AgentResult<Json<Vec<RootRow>>> {
    let mut rows = Vec::with_capacity(ROOTS.len());
    for r in ROOTS {
        let exists = fs::metadata(r.path).await.map(|m| m.is_dir()).unwrap_or(false);
        rows.push(root_row(r, exists));
    }
    Ok(Json(rows))
}

pub async fn list(Query(q): Query<ListQuery>) -> AgentResult<Json<ListResponse>> {
    let root = find_root(&q.root)?;
    let dir = resolve_dir(root, &q.path).await?;

    let opened = open_folder(&dir).await?;
    let mut rd = fs::read_dir(opened.path()).await.map_err(AgentError::Io)?;
    let mut entries: Vec<Entry> = Vec::new();
    let mut truncated = false;
    let mut users: HashMap<u32, String> = HashMap::new();
    let mut groups: HashMap<u32, String> = HashMap::new();

    while let Some(e) = rd.next_entry().await.map_err(AgentError::Io)? {
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let raw_name = e.file_name();
        let path = e.path();
        let meta = match fs::symlink_metadata(&path).await {
            Ok(m) => m,
            Err(_) => continue,
        };
        let ft = meta.file_type();
        let (kind, link_target, link_is_dir) = if ft.is_symlink() {
            let target = fs::read_link(&path)
                .await
                .ok()
                .map(|t| t.to_string_lossy().into_owned());
            let is_dir = fs::metadata(&path).await.map(|m| m.is_dir()).unwrap_or(false);
            ("symlink", target, is_dir)
        } else if ft.is_dir() {
            ("dir", None, false)
        } else if ft.is_file() {
            ("file", None, false)
        } else {
            ("other", None, false)
        };

        entries.push(Entry {
            name: raw_name.to_string_lossy().into_owned(),
            kind,
            size: meta.len(),
            modified: mtime_rfc3339(&meta),
            mode: mode_string(&meta),
            owner: uid_name(owner_uid(&meta), &mut users),
            group: gid_name(owner_gid(&meta), &mut groups),
            link_target,
            link_is_dir,
            locked: raw_name.to_str().is_none() || entry_locked(&dir.join(&raw_name)),
        });
    }

    entries.sort_by(|a, b| {
        let a_dir = a.kind == "dir" || (a.kind == "symlink" && a.link_is_dir);
        let b_dir = b.kind == "dir" || (b.kind == "symlink" && b.link_is_dir);
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let rel = clean_rel(&q.path)?.to_string_lossy().replace('\\', "/");
    Ok(Json(ListResponse {
        root: root_row(root, true),
        path: rel,
        abs_path: dir.to_string_lossy().into_owned(),
        writable: guard_write_into(root, &dir).is_ok(),
        entries,
        truncated,
    }))
}

fn mtime_rfc3339(meta: &std::fs::Metadata) -> Option<String> {
    let t: DateTime<Utc> = meta.modified().ok()?.into();
    Some(t.to_rfc3339_opts(SecondsFormat::Secs, true))
}

#[cfg(unix)]
fn mode_string(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    format!("{:04o}", meta.permissions().mode() & 0o7777)
}

#[cfg(unix)]
fn perm_bits(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(unix)]
fn owner_uid(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.uid()
}

#[cfg(unix)]
fn owner_gid(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.gid()
}

#[cfg(unix)]
fn uid_name(uid: u32, cache: &mut HashMap<u32, String>) -> String {
    cache
        .entry(uid)
        .or_insert_with(|| {
            nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
                .ok()
                .flatten()
                .map(|u| u.name)
                .unwrap_or_else(|| uid.to_string())
        })
        .clone()
}

#[cfg(unix)]
fn gid_name(gid: u32, cache: &mut HashMap<u32, String>) -> String {
    cache
        .entry(gid)
        .or_insert_with(|| {
            nix::unistd::Group::from_gid(nix::unistd::Gid::from_raw(gid))
                .ok()
                .flatten()
                .map(|g| g.name)
                .unwrap_or_else(|| gid.to_string())
        })
        .clone()
}

#[cfg(not(unix))]
fn mode_string(_meta: &std::fs::Metadata) -> String {
    "0000".to_string()
}

#[cfg(not(unix))]
fn perm_bits(_meta: &std::fs::Metadata) -> u32 {
    0o644
}

#[cfg(not(unix))]
fn owner_uid(_meta: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(not(unix))]
fn owner_gid(_meta: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(not(unix))]
fn uid_name(uid: u32, _cache: &mut HashMap<u32, String>) -> String {
    uid.to_string()
}

#[cfg(not(unix))]
fn gid_name(gid: u32, _cache: &mut HashMap<u32, String>) -> String {
    gid.to_string()
}

fn give_to_folder_owner(dir: &Dir, name: &OsStr) {
    let owner = crate::handlers::apps::owner_of_new_app_folder(dir).or_else(|| dir.owner().ok());
    if let Some((uid, gid)) = owner {
        let _ = dir.chown(name, uid, gid);
    }
}

#[derive(Deserialize)]
pub struct CreateReq {
    pub root: String,
    #[serde(default)]
    pub path: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct CreatedResponse {
    pub ok: bool,
    pub path: String,
}

pub async fn mkdir(Json(req): Json<CreateReq>) -> AgentResult<Json<CreatedResponse>> {
    create_entry(req, true).await
}

pub async fn new_file(Json(req): Json<CreateReq>) -> AgentResult<Json<CreatedResponse>> {
    create_entry(req, false).await
}

async fn create_entry(req: CreateReq, is_dir: bool) -> AgentResult<Json<CreatedResponse>> {
    let root = find_root(&req.root)?;
    validate_name(&req.name)?;
    let dir = resolve_dir(root, &req.path).await?;
    let target = guard_new_entry(root, &dir, req.name.as_ref())?;
    let item = Item::at(&target).await?;
    if item.exists()? {
        return Err(AgentError::Conflict(format!(
            "{:?} already exists here",
            req.name
        )));
    }

    if is_dir {
        item.dir.make_dir(&item.name, 0o755)?;
    } else {
        item.dir.create_file(&item.name)?;
        item.dir.chmod(&item.name, 0o644)?;
    }
    give_to_folder_owner(&item.dir, &item.name);

    let rel = join_rel(&req.path, &req.name);
    Ok(Json(CreatedResponse { ok: true, path: rel }))
}

#[derive(Deserialize)]
pub struct RenameReq {
    pub root: String,
    pub path: String,
    pub new_name: String,
}

pub async fn rename(Json(req): Json<RenameReq>) -> AgentResult<Json<CreatedResponse>> {
    let root = find_root(&req.root)?;
    validate_name(&req.new_name)?;
    let src = resolve_leaf(root, &req.path).await?;
    guard_write(root, &src)?;
    let item = Item::at(&src).await?;
    if !item.exists()? {
        return Err(AgentError::NotFound);
    }

    let parent = src
        .parent()
        .ok_or_else(|| AgentError::Invalid("cannot rename this path".into()))?;
    let dst = parent.join(&req.new_name);
    if dst == src {
        return Ok(Json(CreatedResponse {
            ok: true,
            path: req.path,
        }));
    }
    let new_name = OsStr::new(&req.new_name);
    if item.dir.has(new_name)? {
        return Err(AgentError::Conflict(format!(
            "{:?} already exists here",
            req.new_name
        )));
    }
    guard_write(root, &dst)?;
    item.dir.rename(&item.name, &item.dir, new_name).map_err(AgentError::Io)?;

    let parent_rel = clean_rel(&req.path)?
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_string_lossy()
        .into_owned();
    Ok(Json(CreatedResponse {
        ok: true,
        path: join_rel(&parent_rel, &req.new_name),
    }))
}

#[derive(Deserialize)]
pub struct MoveReq {
    pub root: String,
    pub paths: Vec<String>,
    #[serde(default)]
    pub dest: String,
}

#[derive(Serialize)]
pub struct MoveResponse {
    pub ok: bool,
    pub moved: usize,
    pub errors: Vec<String>,
}

pub async fn move_items(Json(req): Json<MoveReq>) -> AgentResult<Json<MoveResponse>> {
    let root = find_root(&req.root)?;
    let dest = resolve_dir(root, &req.dest).await?;
    guard_write_into(root, &dest)?;

    let mut moved = 0usize;
    let mut errors = Vec::new();
    for rel in &req.paths {
        match move_one(root, rel, &dest).await {
            Ok(()) => moved += 1,
            Err(e) => errors.push(format!("{rel}: {e}")),
        }
    }
    Ok(Json(MoveResponse {
        ok: errors.is_empty(),
        moved,
        errors,
    }))
}

async fn move_one(root: &RootDef, rel: &str, dest: &Path) -> AgentResult<()> {
    let src = resolve_leaf(root, rel).await?;
    guard_write(root, &src)?;
    let item = Item::at(&src).await?;
    if !item.exists()? {
        return Err(AgentError::NotFound);
    }
    let name = src
        .file_name()
        .ok_or_else(|| AgentError::Invalid("cannot move this path".into()))?;
    let target = guard_new_entry(root, dest, name)?;
    if target == src {
        return Ok(());
    }
    if dest.starts_with(&src) {
        return Err(AgentError::Invalid(
            "cannot move a folder into itself".into(),
        ));
    }
    let target = Item::at(&target).await?;
    if target.exists()? {
        return Err(AgentError::Conflict("already exists in the destination".into()));
    }
    move_item(item, target, false).await
}

fn join_rel(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

#[derive(Deserialize)]
pub struct UploadQuery {
    pub root: String,
    #[serde(default)]
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[cfg(unix)]
pub(crate) fn available_bytes(path: &Path) -> Option<u64> {
    let s = nix::sys::statvfs::statvfs(path).ok()?;
    Some(s.blocks_available() as u64 * s.fragment_size() as u64)
}

#[cfg(not(unix))]
pub(crate) fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

async fn remove_stale_parts(dir: &Path) {
    let Ok(mut entries) = fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_abandoned_move(&name) {
            let _ = remove_tree(&entry.path()).await;
            continue;
        }
        if !is_upload_part(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()).await else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > std::time::Duration::from_secs(24 * 60 * 60));
        if meta.is_file() && old {
            let _ = fs::remove_file(entry.path()).await;
        }
    }
}

fn is_upload_part(name: &str) -> bool {
    name.strip_prefix(".vps-panel-upload.")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

pub async fn upload(
    Query(q): Query<UploadQuery>,
    body: axum::body::Body,
) -> AgentResult<Json<CreatedResponse>> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let root = find_root(&q.root)?;
    validate_name(&q.name)?;
    let dir = resolve_dir(root, &q.path).await?;
    let target = guard_new_entry(root, &dir, q.name.as_ref())?;
    let item = Item::at(&target).await?;
    if !q.overwrite && item.exists()? {
        return Err(AgentError::Conflict(format!(
            "{:?} already exists here",
            q.name
        )));
    }

    let folder = item.dir.path();
    if let Some(free) = available_bytes(&folder) {
        if free < MIN_FREE_BYTES {
            return Err(AgentError::Conflict(format!(
                "only {} MB free on this filesystem — free some space first",
                free / (1024 * 1024)
            )));
        }
    }

    remove_stale_parts(&folder).await;
    let tmp = OsString::from(format!(".vps-panel-upload.{}.tmp", Uuid::new_v4()));
    let mut file = fs::File::from_std(item.dir.create_file(&tmp)?);
    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;
    let mut since_check: u64 = 0;

    let outcome: AgentResult<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                AgentError::Invalid(format!("upload stream failed: {e}"))
            })?;
            written += chunk.len() as u64;
            since_check += chunk.len() as u64;
            if written > MAX_UPLOAD_BYTES {
                return Err(AgentError::Invalid(format!(
                    "file exceeds the {} GB upload limit",
                    MAX_UPLOAD_BYTES / (1024 * 1024 * 1024)
                )));
            }
            if since_check >= 8 * 1024 * 1024 {
                since_check = 0;
                if let Some(free) = available_bytes(&folder) {
                    if free < MIN_FREE_BYTES {
                        return Err(AgentError::Conflict(
                            "ran out of disk space partway through — upload aborted".into(),
                        ));
                    }
                }
            }
            file.write_all(&chunk).await.map_err(AgentError::Io)?;
        }
        file.flush().await.map_err(AgentError::Io)?;
        file.sync_all().await.map_err(AgentError::Io)
    }
    .await;

    drop(file);
    let old = fs::symlink_metadata(item.path()).await.ok().filter(|old| old.is_file());
    let finished = outcome.and_then(|()| {
        match &old {
            Some(old) => {
                item.dir.chmod(&tmp, perm_bits(old))?;
                let _ = item.dir.chown(&tmp, owner_uid(old), owner_gid(old));
            }
            None => {
                item.dir.chmod(&tmp, 0o644)?;
                give_to_folder_owner(&item.dir, &tmp);
            }
        }
        item.dir.rename(&tmp, &item.dir, &item.name).map_err(AgentError::Io)
    });
    if let Err(e) = finished {
        let _ = item.dir.remove_file(&tmp);
        return Err(e);
    }

    Ok(Json(CreatedResponse {
        ok: true,
        path: join_rel(&q.path, &q.name),
    }))
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    pub root: String,
    pub path: String,
    #[serde(default)]
    pub inline: bool,
}

fn inline_safe(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/avif"
            | "image/bmp"
            | "image/x-icon"
            | "application/pdf"
            | "text/plain"
    )
}

fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("gz" | "tgz") => "application/gzip",
        Some("json") => "application/json",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some(
            "txt" | "md" | "log" | "csv" | "xml" | "yaml" | "yml" | "toml" | "ini" | "conf"
            | "sh" | "rs" | "ts" | "tsx" | "js" | "jsx" | "css" | "sql" | "env",
        ) => "text/plain",
        _ => "application/octet-stream",
    }
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn ascii_fallback_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && !matches!(c, '"' | '\\') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub async fn download(Query(q): Query<DownloadQuery>) -> AgentResult<axum::response::Response> {
    use axum::http::header;
    use tokio::io::AsyncReadExt;

    let (canon, _) = resolve_read_file(&q.root, &q.path).await?;
    let item = Item::at(&canon).await?;
    let file = item.dir.read_file(&item.name)?;
    let length = file.metadata().map_err(AgentError::Io)?.len();

    let name = canon
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    let mime = mime_for(&name);
    let disposition = if q.inline && inline_safe(mime) {
        "inline"
    } else {
        "attachment"
    };
    let ascii_name = ascii_fallback_name(&name);

    let mut file = fs::File::from_std(file);
    let stream = async_stream::stream! {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => yield Ok::<Vec<u8>, std::io::Error>(buf[..n].to_vec()),
                Err(e) => {
                    yield Err(e);
                    break;
                }
            }
        }
    };

    axum::response::Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, length)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "{disposition}; filename=\"{ascii_name}\"; filename*=UTF-8''{}",
                pct_encode(&name)
            ),
        )
        .body(axum::body::Body::from_stream(stream))
        .map_err(|e| AgentError::Other(anyhow::anyhow!("build download response: {e}")))
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TrashMeta {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub root_id: String,
    pub original_path: String,
    pub size: u64,
    pub trashed_at: String,
}

#[derive(Serialize)]
pub struct TrashRow {
    #[serde(flatten)]
    pub meta: TrashMeta,
    pub days_left: i64,
}

#[derive(Deserialize)]
pub struct TrashReq {
    pub root: String,
    pub paths: Vec<String>,
}

#[derive(Serialize)]
pub struct TrashResponse {
    pub ok: bool,
    pub trashed: usize,
    pub errors: Vec<String>,
}

pub async fn trash_items(Json(req): Json<TrashReq>) -> AgentResult<Json<TrashResponse>> {
    let root = find_root(&req.root)?;
    fs_atomic::ensure_dir(Path::new(TRASH_DIR), 0o700).await?;

    let mut trashed = 0usize;
    let mut errors = Vec::new();
    for rel in &req.paths {
        match trash_one(root, rel).await {
            Ok(()) => trashed += 1,
            Err(e) => errors.push(format!("{rel}: {e}")),
        }
    }
    Ok(Json(TrashResponse {
        ok: errors.is_empty(),
        trashed,
        errors,
    }))
}

async fn trash_one(root: &RootDef, rel: &str) -> AgentResult<()> {
    let src = resolve_leaf(root, rel).await?;
    guard_write(root, &src)?;
    trash_path(root, &src).await.map(|_| ())
}

pub(crate) async fn trash_system_path(src: &Path) -> AgentResult<String> {
    let root = find_root("fs")?;
    guard_write(root, src)?;
    fs_atomic::ensure_dir(Path::new(TRASH_DIR), 0o700).await?;
    trash_path(root, src).await
}

async fn trash_path(root: &RootDef, src: &Path) -> AgentResult<String> {
    let item = Item::at(src).await?;
    let meta = fs::symlink_metadata(item.path())
        .await
        .map_err(|_| AgentError::NotFound)?;
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        "symlink"
    } else if ft.is_dir() {
        "dir"
    } else if ft.is_file() {
        "file"
    } else {
        "other"
    };
    let name = src
        .file_name()
        .ok_or_else(|| AgentError::Invalid("cannot delete this path".into()))?
        .to_string_lossy()
        .into_owned();

    let now = Utc::now();
    let id = format!(
        "{}-{}",
        now.format("%Y%m%d%H%M%S"),
        &Uuid::new_v4().to_string()[..8]
    );
    let entry_dir = Path::new(TRASH_DIR).join(&id);
    let payload_dir = entry_dir.join("payload");
    fs_atomic::ensure_dir(&payload_dir, 0o700).await?;

    let payload = Item::at(&payload_dir.join(&name)).await?;
    let manifest = TrashMeta {
        id: id.clone(),
        name,
        kind: kind.to_string(),
        root_id: root.id.to_string(),
        original_path: src.to_string_lossy().into_owned(),
        size: meta.len(),
        trashed_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
    };
    let body = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("serialize trash meta: {e}")))?;
    let moved = async {
        fs_atomic::write(&entry_dir.join("meta.json"), &body, 0o600).await?;
        move_item(item, payload, true).await
    }
    .await;
    if let Err(e) = moved {
        if fs::remove_dir(&payload_dir).await.is_ok() {
            let _ = fs::remove_dir_all(&entry_dir).await;
        }
        return Err(e);
    }
    Ok(id)
}

pub async fn trash_list() -> AgentResult<Json<Vec<TrashRow>>> {
    purge_expired().await;

    let mut rows = Vec::new();
    let mut rd = match fs::read_dir(TRASH_DIR).await {
        Ok(rd) => rd,
        Err(_) => return Ok(Json(rows)),
    };
    while let Ok(Some(e)) = rd.next_entry().await {
        let Some(meta) = read_meta(&e.path()).await else {
            continue;
        };
        rows.push(TrashRow {
            days_left: days_left(&meta),
            meta,
        });
    }
    rows.sort_by(|a, b| b.meta.trashed_at.cmp(&a.meta.trashed_at));
    Ok(Json(rows))
}

async fn read_meta(entry_dir: &Path) -> Option<TrashMeta> {
    let body = fs::read(entry_dir.join("meta.json")).await.ok()?;
    serde_json::from_slice::<TrashMeta>(&body).ok()
}

fn days_left(meta: &TrashMeta) -> i64 {
    let Ok(t) = DateTime::parse_from_rfc3339(&meta.trashed_at) else {
        return 0;
    };
    let expires = t.with_timezone(&Utc) + Duration::days(TRASH_RETENTION_DAYS);
    let secs = (expires - Utc::now()).num_seconds();
    if secs <= 0 {
        return 0;
    }
    (secs + 86_399) / 86_400
}

fn is_expired(meta: &TrashMeta) -> bool {
    let Ok(t) = DateTime::parse_from_rfc3339(&meta.trashed_at) else {
        return false;
    };
    Utc::now() - t.with_timezone(&Utc) > Duration::days(TRASH_RETENTION_DAYS)
}

fn is_safe_trash_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[derive(Deserialize)]
pub struct RestoreReq {
    pub id: String,
}

#[derive(Serialize)]
pub struct RestoreResponse {
    pub ok: bool,
    pub restored_to: String,
}

pub async fn trash_restore(Json(req): Json<RestoreReq>) -> AgentResult<Json<RestoreResponse>> {
    if !is_safe_trash_id(&req.id) {
        return Err(AgentError::Invalid("invalid trash id".into()));
    }
    let entry_dir = Path::new(TRASH_DIR).join(&req.id);
    let meta = read_meta(&entry_dir).await.ok_or(AgentError::NotFound)?;
    let root = find_root(&meta.root_id)?;

    let original = PathBuf::from(&meta.original_path);
    guard_restore(root, &original)?;
    let target = restore_target(root, &original).await?;
    let target = Item::at(&target).await?;
    if target.exists()? {
        return Err(AgentError::Conflict(format!(
            "{} already exists — rename or move it first",
            meta.original_path
        )));
    }

    let payload = Item::at(&entry_dir.join("payload").join(&meta.name)).await?;
    move_item(payload, target, false).await?;
    let _ = remove_trash_entry(&entry_dir).await;
    Ok(Json(RestoreResponse {
        ok: true,
        restored_to: meta.original_path,
    }))
}

async fn restore_target(root: &RootDef, original: &Path) -> AgentResult<PathBuf> {
    let (Some(parent), Some(name)) = (original.parent(), original.file_name()) else {
        return Err(AgentError::Invalid("item has no parent directory".into()));
    };
    let gone = |p: &Path| AgentError::Conflict(format!("{} no longer exists", p.display()));
    let base = fs::canonicalize(root.path)
        .await
        .map_err(|_| gone(Path::new(root.path)))?;
    let dir = fs::canonicalize(parent).await.map_err(|_| gone(parent))?;
    if !dir.starts_with(&base) {
        return Err(AgentError::Invalid(format!(
            "{} now leads outside the {} root",
            parent.display(),
            root.label
        )));
    }
    let target = dir.join(name);
    guard_restore(root, &target)?;
    Ok(target)
}

pub async fn trash_purge_one(AxPath(id): AxPath<String>) -> AgentResult<Json<OkResponse>> {
    if !is_safe_trash_id(&id) {
        return Err(AgentError::Invalid("invalid trash id".into()));
    }
    let entry_dir = Path::new(TRASH_DIR).join(&id);
    if fs::metadata(&entry_dir).await.is_err() {
        return Err(AgentError::NotFound);
    }
    remove_trash_entry(&entry_dir).await.map_err(|e| {
        AgentError::Conflict(format!("not everything could be deleted, so it is still in the trash: {e}"))
    })?;
    Ok(Json(OkResponse::default()))
}

async fn remove_trash_entry(entry_dir: &Path) -> std::io::Result<()> {
    remove_tree(&entry_dir.join("payload")).await?;
    remove_tree(entry_dir).await
}

pub async fn trash_empty() -> AgentResult<Json<OkResponse>> {
    empty_trash_in(Path::new(TRASH_DIR)).await?;
    Ok(Json(OkResponse::default()))
}

async fn empty_trash_in(trash: &Path) -> AgentResult<()> {
    let mut rd = match fs::read_dir(trash).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(AgentError::Io(e)),
    };
    let mut left = Vec::new();
    while let Some(e) = rd.next_entry().await.map_err(AgentError::Io)? {
        let path = e.path();
        let name = read_meta(&path).await.map(|m| m.name);
        if let Err(err) = remove_trash_entry(&path).await {
            let name = name.unwrap_or_else(|| "an item without a name".into());
            left.push(format!("{name} ({err})"));
        }
    }
    if left.is_empty() {
        return Ok(());
    }
    Err(AgentError::Conflict(format!(
        "some items could not be deleted and are still in the trash: {}",
        left.join(", ")
    )))
}

pub async fn purge_expired() {
    purge_expired_in(Path::new(TRASH_DIR)).await;
}

async fn purge_expired_in(trash: &Path) {
    let Ok(mut rd) = fs::read_dir(trash).await else {
        return;
    };
    while let Ok(Some(e)) = rd.next_entry().await {
        let path = e.path();
        let id = e.file_name().to_string_lossy().into_owned();
        let done = match read_meta(&path).await {
            Some(meta) => is_expired(&meta),
            None => is_leftover_entry(&path, &id).await,
        };
        if done {
            match remove_trash_entry(&path).await {
                Ok(()) => tracing::info!(%id, "purged expired trash entry"),
                Err(err) => tracing::warn!(%id, %err, "failed to purge trash entry"),
            }
        }
    }
}

async fn is_leftover_entry(entry_dir: &Path, id: &str) -> bool {
    let without_meta = matches!(
        fs::symlink_metadata(entry_dir.join("meta.json")).await,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    let trashed_at = id
        .split_once('-')
        .and_then(|(at, _)| chrono::NaiveDateTime::parse_from_str(at, "%Y%m%d%H%M%S").ok());
    without_meta && trashed_at.is_some_and(|at| Utc::now().naive_utc() - at > Duration::days(1))
}

pub async fn ensure_drive_dir() {
    if let Err(e) = fs_atomic::ensure_dir(Path::new(DRIVE_DIR), 0o755).await {
        tracing::warn!(path = DRIVE_DIR, %e, "could not create the drive directory");
    }
}

pub async fn purge_loop() {
    loop {
        purge_expired().await;
        tokio::time::sleep(std::time::Duration::from_secs(6 * 60 * 60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> &Path {
        Path::new(s)
    }

    #[test]
    fn protected_covers_the_path_and_everything_under_it() {
        assert!(is_protected(p("/etc/vps-panel")));
        assert!(is_protected(p("/etc/vps-panel/.env")));
        assert!(is_protected(p("/usr/lib/systemd")));
        assert!(is_protected(p("/root/.ssh/authorized_keys")));
        assert!(!is_protected(p("/srv/apps/myapp")));
        assert!(!is_protected(p("/etc/nginx/sites-available/default")));
    }

    #[test]
    fn protected_matching_is_component_wise_not_string_prefix() {
        assert!(!is_protected(p("/usrlocal")));
        assert!(!is_protected(p("/etc/vps-panel-backup")));
        assert!(!is_protected(p("/booted")));
    }

    #[test]
    fn ancestors_of_protected_paths_cannot_be_mutated() {
        assert!(is_protected_ancestor(p("/etc")));
        assert!(is_protected_ancestor(p("/var/lib")));
        assert!(!is_protected_ancestor(p("/srv/apps")));
        assert!(!is_protected_ancestor(p("/etc/vps-panel")));
    }

    #[test]
    fn top_level_directories_are_locked() {
        assert!(is_top_level(p("/")));
        assert!(is_top_level(p("/srv")));
        assert!(is_top_level(p("/opt")));
        assert!(!is_top_level(p("/srv/apps")));
        assert!(!is_top_level(p("/home/adrian")));
    }

    #[test]
    fn ordinary_app_content_is_not_locked() {
        assert!(!entry_locked(p("/srv/apps/myapp")));
        assert!(!entry_locked(p("/srv/apps/myapp/node_modules")));
        assert!(!entry_locked(p("/var/www/example.com/index.html")));
        assert!(!entry_locked(p("/home/adrian/notes.txt")));
    }

    #[test]
    fn clean_rel_rejects_traversal_and_absolute_paths() {
        assert!(clean_rel("..").is_err());
        assert!(clean_rel("foo/../../etc").is_err());
        assert!(clean_rel("foo/..").is_err());
        assert_eq!(clean_rel("/foo/bar").unwrap(), PathBuf::from("foo/bar"));
        assert_eq!(clean_rel("./foo").unwrap(), PathBuf::from("foo"));
        assert_eq!(clean_rel("").unwrap(), PathBuf::from(""));
        assert_eq!(clean_rel("a..b").unwrap(), PathBuf::from("a..b"));
    }

    #[test]
    fn name_validation_matches_what_linux_allows() {
        assert!(validate_name("index.html").is_ok());
        assert!(validate_name(".env.local").is_ok());
        assert!(validate_name("a file with spaces").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name(".").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name(" leading").is_err());
        assert!(validate_name("trailing ").is_err());
        assert!(validate_name(&"x".repeat(256)).is_err());
    }

    #[test]
    fn read_only_roots_refuse_every_mutation() {
        let logs = ROOTS.iter().find(|r| r.id == "logs").unwrap();
        assert!(guard_write(logs, p("/var/log/nginx/access.log")).is_err());
        assert!(guard_write_into(logs, p("/var/log/nginx")).is_err());
    }

    #[test]
    fn nothing_may_be_created_directly_in_slash() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        assert!(guard_write_into(fs_root, p("/")).is_err());
        assert!(guard_write_into(fs_root, p("/srv/apps")).is_ok());
    }

    #[test]
    fn the_fs_root_still_honours_the_protected_list() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        assert!(guard_write(fs_root, p("/etc/vps-panel/.env")).is_err());
        assert!(guard_write(fs_root, p("/etc")).is_err());
        assert!(guard_write(fs_root, p("/srv")).is_err());
        assert!(guard_write(fs_root, p("/srv/apps/myapp")).is_ok());
    }

    #[test]
    fn only_the_uploads_own_part_files_are_recognised() {
        assert!(is_upload_part(&format!(".vps-panel-upload.{}.tmp", Uuid::new_v4())));
        for other in [".vps-panel-upload.tmp", ".vps-panel-upload.notes.tmp", "upload.tmp", ".env"] {
            assert!(!is_upload_part(other), "{other}");
        }
    }

    #[test]
    fn a_new_or_replaced_item_cannot_be_a_protected_path() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        let name = |s: &'static str| std::ffi::OsStr::new(s);
        assert!(guard_new_entry(fs_root, p("/etc"), name("passwd")).is_err());
        assert!(guard_new_entry(fs_root, p("/etc"), name("sudoers.d")).is_err());
        assert!(guard_new_entry(fs_root, p("/root"), name(".ssh")).is_err());
        assert_eq!(
            guard_new_entry(fs_root, p("/etc"), name("motd")).unwrap(),
            PathBuf::from("/etc/motd")
        );
        let drive = ROOTS.iter().find(|r| r.id == "drive").unwrap();
        assert!(guard_new_entry(drive, p("/srv/drive"), name("passwd")).is_ok());
    }

    #[test]
    fn folders_the_server_depends_on_are_locked_and_their_contents_are_not() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        for dir in [
            "/srv/apps",
            "/srv/drive",
            "/var/www",
            "/var/www/vps-panel-acme",
            "/var/backups",
            "/var/log",
            "/etc/nginx",
            "/var/lib/mysql",
            "/var/lib/postgresql",
            "/var/lib/docker",
            "/var/vmail",
            "/etc/postfix",
            "/etc/dovecot",
            "/etc/powerdns",
            "/var/lib/rspamd",
            "/var/spool/postfix",
            "/opt/vps-panel",
        ] {
            assert!(entry_locked(p(dir)), "{dir}");
            assert!(guard_write(fs_root, p(dir)).is_err(), "{dir}");
            assert!(guard_write_into(fs_root, p(dir)).is_ok(), "{dir}");
            assert!(guard_write(fs_root, &p(dir).join("item")).is_ok(), "{dir}");
        }
        let name = |s: &'static str| std::ffi::OsStr::new(s);
        assert!(guard_new_entry(fs_root, p("/srv"), name("apps")).is_err());
        assert!(guard_new_entry(fs_root, p("/var"), name("vmail")).is_err());
        assert!(!entry_locked(p("/srv/apps-old")));
        assert!(!entry_locked(p("/var/vmail/example.com/adrian")));
        assert!(!entry_locked(p("/var/lib/mysql/shop")));
    }

    #[test]
    fn a_kept_folder_in_the_trash_can_still_be_put_back() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        assert!(guard_restore(fs_root, p("/var/vmail")).is_ok());
        assert!(guard_restore(fs_root, p("/srv/apps")).is_ok());
        assert!(guard_restore(fs_root, p("/etc/vps-panel/.env")).is_err());
        assert!(guard_restore(fs_root, p("/etc")).is_err());
        assert!(guard_restore(fs_root, p("/srv")).is_err());
        let logs = ROOTS.iter().find(|r| r.id == "logs").unwrap();
        assert!(guard_restore(logs, p("/var/log/syslog")).is_err());
    }

    #[cfg(unix)]
    fn scratch_tree(files: usize) -> PathBuf {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("files-tree-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        let mut x: u32 = 0x9e37_79b9;
        for i in 0..files {
            let body: Vec<u8> = (0..64 * 1024)
                .map(|_| {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (x >> 24) as u8
                })
                .collect();
            let path = if i % 2 == 0 { dir.join(format!("f{i}")) } else { dir.join(format!("sub/deeper/f{i}")) };
            let mut f = std::fs::File::create(path).unwrap();
            f.write_all(&body).unwrap();
            f.sync_all().unwrap();
        }
        dir
    }

    #[cfg(unix)]
    #[test]
    fn tree_size_counts_everything_in_it_and_follows_no_symlink() {
        const FILE: u64 = 64 * 1024;
        let dir = scratch_tree(4);
        let total = tree_bytes(&dir, u64::MAX);
        assert!(total >= 4 * FILE, "{total}");
        assert!(total < 8 * FILE, "{total}");
        assert!(tree_bytes(&dir.join("f0"), u64::MAX) >= FILE);
        assert_eq!(tree_bytes(&dir.join("missing"), u64::MAX), 0);

        let other = scratch_tree(4);
        std::os::unix::fs::symlink(&other, dir.join("link")).unwrap();
        assert!(tree_bytes(&dir, u64::MAX) < total + FILE);

        let stopped = tree_bytes(&dir, FILE);
        assert!(stopped > FILE && stopped < total, "{stopped}");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cross_device_trash_that_would_fill_the_disk_is_refused() {
        const MB: u64 = 1024 * 1024;
        let dir = scratch_tree(32);
        assert!(check_fits_in_trash(&dir, &dir, MIN_FREE_BYTES + 64 * MB).await.is_ok());
        for free in [MIN_FREE_BYTES + MB, MIN_FREE_BYTES / 2] {
            let err = check_fits_in_trash(&dir, &dir, free).await.unwrap_err();
            assert!(matches!(err, AgentError::Conflict(_)), "{err}");
            let msg = err.to_string();
            assert!(msg.contains("does not fit") && msg.contains("terminal"), "{msg}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restore_follows_the_folder_as_it_resolves_now() {
        let fs_root = ROOTS.iter().find(|r| r.id == "fs").unwrap();
        let dir = std::env::temp_dir().join(format!("files-restore-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        std::os::unix::fs::symlink("/usr", dir.join("swapped")).unwrap();

        let canon = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(
            restore_target(fs_root, &dir.join("plain/item")).await.unwrap(),
            canon.join("plain/item")
        );
        assert!(restore_target(fs_root, &dir.join("swapped/item")).await.is_err());
        assert!(restore_target(fs_root, &dir.join("gone/item")).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_drive_root_is_writable_and_ordinary() {
        let drive = ROOTS.iter().find(|r| r.id == "drive").unwrap();
        assert_eq!(drive.path, "/srv/drive");
        assert!(drive.writable);
        assert!(!entry_locked(p("/srv/drive/photos/2026")));
        assert!(guard_write(drive, p("/srv/drive/notes.txt")).is_ok());
        assert!(guard_write_into(drive, p("/srv/drive")).is_ok());
    }

    #[test]
    fn scriptable_types_are_never_served_inline() {
        assert!(!inline_safe(mime_for("payload.svg")));
        assert!(!inline_safe(mime_for("payload.html")));
        assert!(!inline_safe(mime_for("archive.zip")));
        assert!(inline_safe(mime_for("photo.PNG")));
        assert!(inline_safe(mime_for("scan.pdf")));
        assert!(inline_safe(mime_for("notes.md")));
    }

    #[test]
    fn mime_lookup_is_extension_based_and_falls_back() {
        assert_eq!(mime_for("a.jpeg"), "image/jpeg");
        assert_eq!(mime_for("a.JPG"), "image/jpeg");
        assert_eq!(mime_for("server.conf"), "text/plain");
        assert_eq!(mime_for("no-extension"), "application/octet-stream");
        assert_eq!(mime_for("mystery.qqq"), "application/octet-stream");
    }

    #[test]
    fn filenames_survive_the_content_disposition_header() {
        assert_eq!(pct_encode("plain.txt"), "plain.txt");
        assert_eq!(pct_encode("a b.txt"), "a%20b.txt");
        assert_eq!(pct_encode("š.txt"), "%C5%A1.txt");
        assert_eq!(pct_encode("a\nb"), "a%0Ab");
        let fallback = ascii_fallback_name("a\u{1b}b\u{7f}\"c\nš.txt");
        assert_eq!(fallback, "a_b__c__.txt");
        assert!(axum::http::HeaderValue::from_str(&fallback).is_ok());
    }

    #[test]
    fn trash_ids_are_constrained_to_what_we_generate() {
        assert!(is_safe_trash_id("20260815143007-1f4c8a2b"));
        assert!(!is_safe_trash_id("../../etc"));
        assert!(!is_safe_trash_id("has/slash"));
        assert!(!is_safe_trash_id(""));
        assert!(!is_safe_trash_id(&"a".repeat(65)));
    }

    #[test]
    fn expiry_is_measured_from_the_manifest_timestamp() {
        let mut meta = TrashMeta {
            id: "x".into(),
            name: "old".into(),
            kind: "file".into(),
            root_id: "apps".into(),
            original_path: "/srv/apps/old".into(),
            size: 0,
            trashed_at: (Utc::now() - Duration::days(31))
                .to_rfc3339_opts(SecondsFormat::Secs, true),
        };
        assert!(is_expired(&meta));
        assert_eq!(days_left(&meta), 0);

        meta.trashed_at = (Utc::now() - Duration::days(2))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        assert!(!is_expired(&meta));
        assert_eq!(days_left(&meta), TRASH_RETENTION_DAYS - 2);

        meta.trashed_at = "not a timestamp".into();
        assert!(!is_expired(&meta));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("files-{name}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_to_another_disk_lands_whole_and_then_leaves_the_source() {
        let dir = scratch("across");
        std::fs::create_dir_all(dir.join("from/tree/sub")).unwrap();
        std::fs::write(dir.join("from/tree/sub/file"), b"body").unwrap();
        std::fs::create_dir(dir.join("to")).unwrap();
        let old = dir.join("to").join(format!("{MOVE_PART}{}.{}.tmp", Uuid::new_v4(), Uuid::new_v4()));
        std::fs::create_dir(&old).unwrap();

        let src = Item::at(&dir.join("from/tree")).await.unwrap();
        let dst = Item::at(&dir.join("to/tree")).await.unwrap();
        move_across(src, dst).await.unwrap();
        assert_eq!(std::fs::read(dir.join("to/tree/sub/file")).unwrap(), b"body");
        assert!(!dir.join("from/tree").exists() && !old.exists());

        std::fs::write(dir.join("from/tree"), b"new").unwrap();
        let src = Item::at(&dir.join("from/tree")).await.unwrap();
        let dst = Item::at(&dir.join("to/tree")).await.unwrap();
        assert!(move_across(src, dst).await.is_err());
        assert_eq!(std::fs::read(dir.join("from/tree")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.join("to")).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_move_of_this_run_is_never_taken_for_a_leftover() {
        assert!(!is_abandoned_move(&format!("{}{}.tmp", move_part_prefix(), Uuid::new_v4())));
        assert!(is_abandoned_move(&format!("{MOVE_PART}{}.{}.tmp", Uuid::new_v4(), Uuid::new_v4())));
        for other in [".vps-panel-move.notes.tmp", ".vps-panel-move.a.b.tmp", "notes.tmp"] {
            assert!(!is_abandoned_move(other), "{other}");
        }
    }

    #[tokio::test]
    async fn a_move_that_does_not_fit_on_the_other_disk_is_refused() {
        let dir = scratch("fits");
        std::fs::write(dir.join("file"), vec![1u8; 64 * 1024]).unwrap();
        assert!(check_fits(&dir, &dir, MIN_FREE_BYTES + 64 * 1024 * 1024).await.is_ok());
        assert!(check_fits(&dir, &dir, MIN_FREE_BYTES).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn trash_entry(trash: &Path, days_ago: i64, meta: Option<&str>) -> PathBuf {
        let at = Utc::now() - Duration::days(days_ago);
        let id = format!("{}-{}", at.format("%Y%m%d%H%M%S"), &Uuid::new_v4().to_string()[..8]);
        let entry = trash.join(&id);
        std::fs::create_dir_all(entry.join("payload/folder")).unwrap();
        std::fs::write(entry.join("payload/folder/file"), b"x").unwrap();
        if let Some(name) = meta {
            let meta = TrashMeta {
                id,
                name: name.into(),
                kind: "dir".into(),
                root_id: "drive".into(),
                original_path: format!("/srv/drive/{name}"),
                size: 1,
                trashed_at: at.to_rfc3339(),
            };
            std::fs::write(entry.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
        }
        entry
    }

    #[tokio::test]
    async fn the_purge_removes_expired_items_and_leftovers_only() {
        let trash = scratch("purge");
        let fresh = trash_entry(&trash, 3, Some("fresh"));
        let expired = trash_entry(&trash, TRASH_RETENTION_DAYS + 1, Some("expired"));
        let leftover = trash_entry(&trash, 2, None);
        let starting = trash_entry(&trash, 0, None);
        let damaged = trash_entry(&trash, 90, None);
        std::fs::write(damaged.join("meta.json"), b"{").unwrap();
        purge_expired_in(&trash).await;
        assert!(fresh.exists() && starting.exists() && damaged.exists());
        assert!(!expired.exists() && !leftover.exists());

        empty_trash_in(&trash).await.unwrap();
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 0);
        std::fs::remove_dir_all(&trash).unwrap();
        assert!(empty_trash_in(&trash).await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_name_that_is_not_text_is_listed_as_locked() {
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch("names");
        std::fs::write(dir.join("plain"), b"").unwrap();
        std::fs::write(dir.join(OsStr::from_bytes(b"caf\xe9")), b"").unwrap();
        let path = dir.to_string_lossy().trim_start_matches('/').to_string();
        let Json(listed) = list(Query(ListQuery { root: "fs".into(), path })).await.unwrap();
        let locked: Vec<bool> = listed.entries.iter().map(|e| e.locked).collect();
        assert_eq!(listed.entries.len(), 2);
        assert_eq!(locked, [true, false]);
        assert!(listed.entries[0].name.contains('\u{fffd}'));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
