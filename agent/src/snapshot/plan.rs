use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub enum ChildFilter {
    All,
    Only(Vec<String>),
    Except(Vec<String>),
    Prefix(Vec<String>),
    Contains(String),
}

impl ChildFilter {
    fn keeps(&self, name: &str) -> bool {
        match self {
            ChildFilter::All => true,
            ChildFilter::Only(names) => names.iter().any(|n| n == name),
            ChildFilter::Except(names) => !names.iter().any(|n| n == name),
            ChildFilter::Prefix(prefixes) => prefixes.iter().any(|p| name.starts_with(p.as_str())),
            ChildFilter::Contains(part) => name.contains(part.as_str()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Root {
    pub path: PathBuf,
    pub children: ChildFilter,
}

impl Root {
    fn all(path: &str) -> Root {
        Root { path: PathBuf::from(path), children: ChildFilter::All }
    }

    fn with(path: &str, children: ChildFilter) -> Root {
        Root { path: PathBuf::from(path), children }
    }
}

#[derive(Clone, Debug)]
pub struct Section {
    pub id: &'static str,
    pub title: &'static str,
    pub roots: Vec<Root>,
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub home_dirs: Vec<PathBuf>,
    pub docker_volumes: Vec<(String, PathBuf)>,
    pub redis_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlanOptions {
    pub include_drive: bool,
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

pub fn plan_sections(facts: &Facts, opts: &PlanOptions) -> Vec<Section> {
    let mut sections = vec![
        Section {
            id: "config",
            title: "Panel and service settings",
            roots: vec![
                Root::with(
                    "/etc/vps-panel",
                    ChildFilter::Except(names(&[
                        ".env",
                        "agent.token",
                        "backup.key",
                        "backup-offsite.json",
                        "installed-commit",
                        "installed-commit.pending",
                        "failed-update",
                        "firewall-set",
                        "panel-vhost.saved",
                    ])),
                ),
                Root::with(
                    "/etc/nginx",
                    ChildFilter::Only(names(&[
                        "sites-available",
                        "sites-enabled",
                        "vps-redirects",
                        "vps-panel-access.conf",
                    ])),
                ),
                Root::with(
                    "/etc/systemd/system",
                    ChildFilter::Prefix(names(&["vps-app-", "mariadb.service.d"])),
                ),
                Root::all("/etc/postfix"),
                Root::all("/etc/dovecot"),
                Root::all("/etc/rspamd"),
                Root::all("/etc/powerdns"),
                Root::all("/var/lib/rspamd/dkim"),
                Root::with("/etc/cron.d", ChildFilter::Prefix(names(&["vps-panel-"]))),
                Root::with("/etc/fail2ban/jail.d", ChildFilter::Contains("vps-panel".into())),
                Root::with("/etc/ufw", ChildFilter::Only(names(&["user.rules", "user6.rules"]))),
                Root::with("/etc/ssh/sshd_config.d", ChildFilter::Only(names(&["00-vps-panel.conf"]))),
                Root::with("/etc/sysctl.d", ChildFilter::Prefix(names(&["99-vps-panel"]))),
                Root::with(
                    "/etc/mysql/mariadb.conf.d",
                    ChildFilter::Only(names(&["99-vps-panel-docker.cnf"])),
                ),
                Root::all("/root/.ssh"),
            ],
        },
        Section { id: "certs", title: "Let's Encrypt (certbot)", roots: vec![Root::all("/etc/letsencrypt")] },
        Section { id: "mail", title: "Mailboxes", roots: vec![Root::all("/var/vmail")] },
        Section {
            id: "apps",
            title: "Apps",
            roots: vec![Root::all("/srv/apps"), Root::all("/var/lib/vps-panel-git")],
        },
        Section {
            id: "web",
            title: "Website folders",
            roots: vec![Root::with("/var/www", ChildFilter::Except(names(&["vps-panel-acme"])))],
        },
    ];

    if !facts.home_dirs.is_empty() {
        sections.push(Section {
            id: "homes",
            title: "Home folders of /users accounts",
            roots: facts.home_dirs.iter().map(|p| Root { path: p.clone(), children: ChildFilter::All }).collect(),
        });
    }

    let mut services: Vec<Root> = facts
        .docker_volumes
        .iter()
        .map(|(_, data)| Root { path: data.clone(), children: ChildFilter::All })
        .collect();
    if let Some(redis) = &facts.redis_dir {
        services.push(Root { path: redis.clone(), children: ChildFilter::All });
    }
    if !services.is_empty() {
        sections.push(Section { id: "docker", title: "Docker volumes and Redis", roots: services });
    }

    if opts.include_drive {
        sections.push(Section {
            id: "drive",
            title: "Drive",
            roots: vec![Root::with("/srv/drive", ChildFilter::Except(names(&["restores"])))],
        });
    }
    sections
}

#[derive(Clone, Debug)]
pub struct Excludes {
    paths: Vec<PathBuf>,
    dir_suffixes: Vec<String>,
}

impl Default for Excludes {
    fn default() -> Self {
        Excludes {
            paths: [
                super::format::SNAPSHOT_DIR,
                "/var/backups/vps-panel-db-dumps",
                "/var/backups/vps-panel",
                "/var/lib/vps-panel",
                "/srv/drive/restores",
            ]
            .iter()
            .map(PathBuf::from)
            .collect(),
            dir_suffixes: vec!["/.next/cache".to_string()],
        }
    }
}

impl Excludes {
    pub fn with_paths(mut self, extra: impl IntoIterator<Item = PathBuf>) -> Self {
        self.paths.extend(extra);
        self
    }

    fn excluded(&self, path: &Path, is_dir: bool) -> bool {
        if self.paths.iter().any(|p| path == p || path.starts_with(p)) {
            return true;
        }
        if is_dir {
            let s = path.to_string_lossy();
            return self.dir_suffixes.iter().any(|suffix| s.ends_with(suffix.as_str()));
        }
        false
    }
}

pub enum Found<'a> {
    Dir(&'a Path, &'a std::fs::Metadata),
    File(&'a Path, &'a std::fs::Metadata),
    Symlink(&'a Path, &'a std::fs::Metadata),
    Special(&'a Path),
    OtherFilesystem(&'a Path),
    Unreadable(&'a Path, std::io::Error),
}

pub fn walk(root: &Root, excludes: &Excludes, visit: &mut dyn FnMut(Found) -> bool) {
    let Ok(meta) = std::fs::symlink_metadata(&root.path) else { return };
    if excludes.excluded(&root.path, meta.is_dir()) {
        return;
    }
    if !meta.is_dir() {
        visit_one(&root.path, &meta, visit);
        return;
    }
    let dev = meta.dev();
    if !visit(Found::Dir(&root.path, &meta)) {
        return;
    }
    let mut first_level = true;
    let mut stack: Vec<PathBuf> = vec![root.path.clone()];
    let mut seen: HashSet<PathBuf> = HashSet::new();
    while let Some(dir) = stack.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let mut children: Vec<(std::ffi::OsString, PathBuf)> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| (e.file_name(), e.path())).collect(),
            Err(e) => {
                if !visit(Found::Unreadable(&dir, e)) {
                    return;
                }
                continue;
            }
        };
        children.sort_by(|a, b| a.0.cmp(&b.0));
        let filter_here = first_level && dir == root.path;
        first_level = false;
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for (name, path) in children {
            if filter_here && !root.children.keeps(&name.to_string_lossy()) {
                continue;
            }
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    if !visit(Found::Unreadable(&path, e)) {
                        return;
                    }
                    continue;
                }
            };
            if excludes.excluded(&path, meta.is_dir()) {
                continue;
            }
            if meta.is_dir() {
                if meta.dev() != dev {
                    if !visit(Found::OtherFilesystem(&path)) {
                        return;
                    }
                    continue;
                }
                if !visit(Found::Dir(&path, &meta)) {
                    return;
                }
                subdirs.push(path);
            } else if !visit_one(&path, &meta, visit) {
                return;
            }
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
}

fn visit_one(path: &Path, meta: &std::fs::Metadata, visit: &mut dyn FnMut(Found) -> bool) -> bool {
    let ft = meta.file_type();
    if ft.is_symlink() {
        visit(Found::Symlink(path, meta))
    } else if ft.is_file() {
        visit(Found::File(path, meta))
    } else {
        visit(Found::Special(path))
    }
}

pub fn estimate(section: &Section, excludes: &Excludes) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    for root in &section.roots {
        walk(root, excludes, &mut |found| {
            match found {
                Found::File(_, m) => {
                    bytes += m.len();
                    files += 1;
                }
                Found::Dir(..) | Found::Symlink(..) => files += 1,
                _ => {}
            }
            true
        });
    }
    (bytes, files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(sections: &[Section]) -> Vec<&'static str> {
        sections.iter().map(|s| s.id).collect()
    }

    #[test]
    fn drive_only_when_asked() {
        let facts = Facts::default();
        assert!(!ids(&plan_sections(&facts, &PlanOptions { include_drive: false })).contains(&"drive"));
        assert!(ids(&plan_sections(&facts, &PlanOptions { include_drive: true })).contains(&"drive"));
    }

    #[test]
    fn secrets_and_machine_identity_are_never_planned() {
        let sections = plan_sections(
            &Facts { home_dirs: vec![PathBuf::from("/home/ann")], ..Default::default() },
            &PlanOptions { include_drive: true },
        );
        let roots: Vec<&Root> = sections.iter().flat_map(|s| s.roots.iter()).collect();
        for r in &roots {
            let p = r.path.to_string_lossy();
            assert!(!p.starts_with("/var/lib/tailscale"), "{p}");
            assert!(!p.starts_with("/etc/ssh/ssh_host"), "{p}");
            assert!(p != "/etc/ssh", "{p}");
            assert!(p != "/etc/shadow", "{p}");
        }
        let vps = roots.iter().find(|r| r.path == Path::new("/etc/vps-panel")).unwrap();
        for secret in [".env", "agent.token", "backup.key", "backup-offsite.json"] {
            assert!(!vps.children.keeps(secret), "{secret}");
        }
        assert!(vps.children.keeps("certs"));
        for of_this_server in ["installed-commit", "failed-update", "firewall-set", "panel-vhost.saved"] {
            assert!(!vps.children.keeps(of_this_server), "{of_this_server}");
        }
        let units = roots.iter().find(|r| r.path == Path::new("/etc/systemd/system")).unwrap();
        assert!(units.children.keeps("vps-app-shop.service"));
        assert!(units.children.keeps("vps-app-shop.service.d"));
        assert!(!units.children.keeps("ssh.service"));
        assert!(!units.children.keeps("multi-user.target.wants"));
    }

    #[test]
    fn walk_follows_filters_excludes_and_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("apps");
        std::fs::create_dir_all(root.join("shop/.next/cache")).unwrap();
        std::fs::create_dir_all(root.join("shop/node_modules/x")).unwrap();
        std::fs::write(root.join("shop/.next/cache/big"), b"cache").unwrap();
        std::fs::write(root.join("shop/node_modules/x/index.js"), b"js").unwrap();
        std::fs::write(root.join("shop/app.db"), b"db").unwrap();
        std::fs::write(root.join("shop/app.db-wal"), b"w").unwrap();
        std::os::unix::fs::symlink("app.db", root.join("shop/link")).unwrap();
        std::fs::create_dir_all(root.join("skipme")).unwrap();
        std::fs::write(root.join("skipme/f"), b"x").unwrap();

        let r = Root { path: root.clone(), children: ChildFilter::Except(vec!["skipme".into()]) };
        let mut seen: Vec<String> = Vec::new();
        walk(&r, &Excludes::default(), &mut |found| {
            let (kind, p) = match found {
                Found::Dir(p, _) => ("d", p),
                Found::File(p, _) => ("f", p),
                Found::Symlink(p, _) => ("l", p),
                _ => return true,
            };
            seen.push(format!("{kind} {}", p.strip_prefix(&root).unwrap().display()));
            true
        });
        let pos = |s: &str| seen.iter().position(|x| x == s).unwrap_or_else(|| panic!("{s} in {seen:?}"));
        assert!(!seen.iter().any(|s| s.contains("skipme")), "{seen:?}");
        assert!(!seen.iter().any(|s| s.contains(".next/cache")), "{seen:?}");
        assert!(seen.contains(&"f shop/node_modules/x/index.js".to_string()), "{seen:?}");
        assert!(pos("f shop/app.db") < pos("f shop/app.db-wal"));
        assert!(seen.contains(&"l shop/link".to_string()));

        let (bytes, _) = estimate(
            &Section { id: "t", title: "t", roots: vec![r] },
            &Excludes::default(),
        );
        assert_eq!(bytes, 2 + 2 + 1);
    }
}
