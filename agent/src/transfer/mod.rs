pub mod cutover;
pub mod source;
pub mod target;

use crate::snapshot::format::{PanelInfo, Platform, SourceInfo};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const KIND: &str = "vps-panel-transfer";
pub const FORMAT: u32 = 1;
pub const EXTENSION: &str = ".vpsxfer.tar.zst.age";
pub const OUT_DIR: &str = "/var/backups/vps-panel-transfers";
pub const IN_DIR: &str = "/var/backups/vps-panel-transfers/incoming";
pub const STAGE_DIR: &str = "/var/lib/vps-panel-transfer";
pub const LINK_PREFIX: &str = "/api/transfer-pull/";

pub const APPS_ETC: &str = "/etc/vps-panel/apps";
pub const UNIT_DIR: &str = "/etc/systemd/system";
pub const SITES_AVAILABLE: &str = "/etc/nginx/sites-available";
pub const SITES_ENABLED: &str = "/etc/nginx/sites-enabled";
pub const CERTS: &str = "/etc/vps-panel/certs";
pub const REDIRECTS: &str = "/etc/nginx/vps-redirects";
pub const MIRRORS: &str = "/var/lib/vps-panel-git";
pub const VOLUMES: &str = "/var/lib/docker/volumes";
pub const ROOT_SSH: &str = "/root/.ssh";
pub const VMAIL: &str = "/var/vmail";
pub const DKIM_DIR: &str = "/var/lib/rspamd/dkim";

pub fn is_valid_id(id: &str) -> bool {
    id.len() == 20 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn bundle_name(id: &str) -> String {
    format!("xfer-{id}")
}

pub fn is_valid_bundle_name(name: &str) -> bool {
    name.strip_prefix("xfer-").is_some_and(is_valid_id)
}

pub fn bundle_file(name: &str) -> String {
    format!("{name}{EXTENSION}")
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Selection {
    pub apps: Vec<String>,
    pub sites: Vec<String>,
    pub zones: Vec<String>,
    pub postgres: Vec<String>,
    pub mariadb: Vec<String>,
    pub mail: Vec<String>,
    pub ssh_keys: Vec<SshKeyPick>,
    pub keypairs: Vec<String>,
    pub stop_apps: Vec<String>,
    pub keep_stopped: Vec<String>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
            && self.sites.is_empty()
            && self.zones.is_empty()
            && self.postgres.is_empty()
            && self.mariadb.is_empty()
            && self.mail.is_empty()
            && self.ssh_keys.is_empty()
            && self.keypairs.is_empty()
    }

    pub fn count(&self) -> usize {
        self.apps.len()
            + self.sites.len()
            + self.zones.len()
            + self.postgres.len()
            + self.mariadb.len()
            + self.mail.len()
            + self.ssh_keys.len()
            + self.keypairs.len()
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SshKeyPick {
    pub user: String,
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Manifest {
    pub kind: String,
    pub format: u32,
    pub id: String,
    pub created_at: String,
    pub panel: PanelInfo,
    pub source: SourceInfo,
    pub platform: Platform,
    pub apps: Vec<AppItem>,
    pub sites: Vec<SiteItem>,
    pub zones: Vec<ZoneItem>,
    pub postgres: Vec<PgItem>,
    pub mariadb: Vec<MariaItem>,
    pub keypairs: Vec<KeypairItem>,
    pub mail: Vec<MailItem>,
    pub ssh_keys: Vec<SshKeyItem>,
    pub folders: Vec<String>,
    pub total_bytes: u64,
    pub warnings: Vec<String>,
    pub sync_since: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AppItem {
    pub name: String,
    pub source_dir: String,
    pub port: u16,
    pub subdomain: String,
    pub runtime: String,
    pub repo_url: String,
    pub folder: Option<String>,
    pub comment: Option<String>,
    pub row: Map<String, Value>,
    pub docker_volumes: Vec<String>,
    pub docker_image: bool,
    pub own_vhost: bool,
    pub cert: bool,
    pub redirects: bool,
    pub mirror: bool,
    pub unit_dropin: bool,
    pub routed_by_site: bool,
    pub keypair: Option<String>,
    pub stop_during_copy: bool,
    pub keep_stopped: bool,
    pub stopped: bool,
    pub bytes: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SiteItem {
    pub domain: String,
    pub mode: String,
    pub upstream_port: Option<u16>,
    pub folder_path: Option<String>,
    pub row: Map<String, Value>,
    pub redirect_rows: Vec<Map<String, Value>>,
    pub cert: bool,
    pub redirects: bool,
    pub bytes: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ZoneItem {
    pub name: String,
    pub records: usize,
    pub dnssec: bool,
    pub row: Map<String, Value>,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PgItem {
    pub name: String,
    pub owner: String,
    pub roles: Vec<String>,
    pub vector: bool,
    pub bytes: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MariaItem {
    pub name: String,
    pub accounts: Vec<String>,
    pub bytes: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct KeypairItem {
    pub name: String,
    pub public_key: String,
    pub host_block: String,
    pub needed_by: Vec<String>,
    pub picked: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MailboxInfo {
    pub email: String,
    pub quota_mb: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MailItem {
    pub name: String,
    pub mailboxes: Vec<MailboxInfo>,
    pub forwarders: usize,
    pub dkim: bool,
    pub dkim_public: String,
    pub cert: bool,
    pub bytes: u64,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SshKeyItem {
    pub user: String,
    pub fingerprint: String,
    pub line: String,
    pub key_type: String,
    pub comment: String,
}

pub fn mail_local_ok(local: &str) -> bool {
    let b = local.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0] != b'.'
        && b[b.len() - 1] != b'.'
        && !local.contains("..")
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-' | b'+'))
}

pub fn linux_user_ok(user: &str) -> bool {
    let b = user.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

pub fn ssh_line_ok(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.len() > 16 * 1024 || t.chars().any(|c| c.is_control()) {
        return false;
    }
    let first = t.split_whitespace().next().unwrap_or("");
    first.starts_with("ssh-") || first.starts_with("ecdsa-") || first.starts_with("sk-")
}

pub fn keypair_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && !b[0].is_ascii_uppercase()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && !b[b.len() - 1].is_ascii_uppercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

pub fn source_dir_ok(dir: &str) -> bool {
    if dir.is_empty() {
        return true;
    }
    if !dir.starts_with('/') || dir.contains("//") || dir.chars().any(|c| c.is_control()) {
        return false;
    }
    let p = Path::new(dir);
    if p.components().any(|c| !matches!(c, std::path::Component::RootDir | std::path::Component::Normal(_))) {
        return false;
    }
    let parts: Vec<&str> = dir.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["srv", "apps", _, ..] | ["var", "www", _, ..] | ["srv", "www", _, ..] => true,
        ["home", user, _, ..] => *user != "." && !user.is_empty(),
        _ => false,
    }
}

pub fn folder_path_ok(dir: &str) -> bool {
    !dir.is_empty() && source_dir_ok(dir)
}

pub fn pg_name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

pub fn maria_name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 64 && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

pub fn check_manifest(m: &Manifest) -> Result<(), String> {
    if m.kind != KIND {
        return Err("not a transfer bundle".into());
    }
    if m.format > FORMAT {
        return Err(format!("the transfer is in format {}, newer than this panel reads ({FORMAT}); update this panel first", m.format));
    }
    if !is_valid_id(&m.id) {
        return Err("the transfer id is not valid".into());
    }
    if m.sync_since.is_some()
        && !(m.apps.is_empty()
            && m.sites.is_empty()
            && m.zones.is_empty()
            && m.postgres.is_empty()
            && m.mariadb.is_empty()
            && m.keypairs.is_empty()
            && m.ssh_keys.is_empty())
    {
        return Err("a mail sync may only hold mail".into());
    }
    let mut seen = BTreeSet::new();
    for a in &m.apps {
        crate::validate::validate_name(&a.name).map_err(|_| format!("app name {:?} is not valid", a.name))?;
        if !seen.insert(format!("app:{}", a.name)) {
            return Err(format!("app {} is listed twice", a.name));
        }
        if !a.subdomain.is_empty() && !crate::validate::is_safe_subdomain(&a.subdomain) {
            return Err(format!("app {}: domain {:?} is not valid", a.name, a.subdomain));
        }
        if !source_dir_ok(&a.source_dir) {
            return Err(format!("app {}: folder {} is outside the folders a transfer may write", a.name, a.source_dir));
        }
        if !crate::validate::is_unit_path(&a.source_dir) {
            return Err(format!("app {}: folder {} has a space or a character its service cannot use", a.name, a.source_dir));
        }
        if !matches!(a.runtime.as_str(), "node" | "docker") {
            return Err(format!("app {}: unknown runtime {}", a.name, a.runtime));
        }
        if a.port < 1024 {
            return Err(format!("app {}: port {} is not valid", a.name, a.port));
        }
        if let Some(k) = &a.keypair {
            if !keypair_name_ok(k) {
                return Err(format!("app {}: key name {k:?} is not valid", a.name));
            }
        }
        for v in &a.docker_volumes {
            if !volume_name_ok(&a.name, v) {
                return Err(format!("app {}: volume {v:?} does not belong to it", a.name));
            }
        }
    }
    for s in &m.sites {
        if !crate::validate::is_safe_subdomain(&s.domain) {
            return Err(format!("site {:?} is not a valid name", s.domain));
        }
        if !seen.insert(format!("site:{}", s.domain)) {
            return Err(format!("site {} is listed twice", s.domain));
        }
        match s.mode.as_str() {
            "port" => {}
            "folder" => {
                if !s.folder_path.as_deref().is_some_and(folder_path_ok) {
                    return Err(format!("site {}: its folder is outside the folders a transfer may write", s.domain));
                }
            }
            other => return Err(format!("site {}: unknown mode {other}", s.domain)),
        }
    }
    for z in &m.zones {
        if !crate::handlers::dns::is_valid_zone(&z.name) {
            return Err(format!("zone {:?} is not valid", z.name));
        }
        if !seen.insert(format!("zone:{}", z.name)) {
            return Err(format!("zone {} is listed twice", z.name));
        }
    }
    for p in &m.postgres {
        if !pg_name_ok(&p.name) || p.roles.iter().any(|r| !pg_name_ok(r)) {
            return Err(format!("PostgreSQL database {:?} or one of its roles has a name the panel does not accept", p.name));
        }
        if crate::handlers::postgres::is_reserved_db(&p.name) {
            return Err(format!("PostgreSQL database {} is reserved", p.name));
        }
    }
    for d in &m.mariadb {
        if !maria_name_ok(&d.name) || crate::handlers::databases::is_reserved_db(&d.name) {
            return Err(format!("MariaDB database {:?} cannot be transferred", d.name));
        }
    }
    for k in &m.keypairs {
        if !keypair_name_ok(&k.name) {
            return Err(format!("key name {:?} is not valid", k.name));
        }
        if !seen.insert(format!("keypair:{}", k.name)) {
            return Err(format!("key {} is listed twice", k.name));
        }
    }
    for d in &m.mail {
        if !crate::validate::is_safe_subdomain(&d.name) {
            return Err(format!("mail domain {:?} is not valid", d.name));
        }
        if !seen.insert(format!("mail:{}", d.name)) {
            return Err(format!("mail domain {} is listed twice", d.name));
        }
        for b in &d.mailboxes {
            let ok = b.email.rsplit_once('@').is_some_and(|(local, dom)| dom == d.name && mail_local_ok(local));
            if !ok {
                return Err(format!("mailbox {:?} does not belong to {}", b.email, d.name));
            }
        }
    }
    for k in &m.ssh_keys {
        if !linux_user_ok(&k.user) {
            return Err(format!("user name {:?} is not valid", k.user));
        }
        if !ssh_line_ok(&k.line) || k.fingerprint.is_empty() {
            return Err(format!("the key for {} is not a valid SSH public key", k.user));
        }
        if !seen.insert(format!("ssh:{}:{}", k.user, k.fingerprint)) {
            return Err(format!("a key for {} is listed twice", k.user));
        }
    }
    Ok(())
}

pub fn volume_name_ok(app: &str, vol: &str) -> bool {
    vol.strip_prefix(&format!("vps-app-{app}-"))
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

pub fn app_paths(a: &AppItem) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !a.source_dir.is_empty() {
        out.push(PathBuf::from(&a.source_dir));
    }
    out.push(PathBuf::from(format!("{APPS_ETC}/{}.env", a.name)));
    if a.runtime == "docker" {
        out.push(PathBuf::from(format!("{APPS_ETC}/{}.docker.json", a.name)));
    }
    out.push(PathBuf::from(format!("{UNIT_DIR}/vps-app-{}.service", a.name)));
    if a.unit_dropin {
        out.push(PathBuf::from(format!("{UNIT_DIR}/vps-app-{}.service.d", a.name)));
    }
    if !a.subdomain.is_empty() {
        if a.own_vhost {
            out.push(PathBuf::from(format!("{SITES_AVAILABLE}/{}", a.subdomain)));
            out.push(PathBuf::from(format!("{SITES_ENABLED}/{}", a.subdomain)));
        }
        if a.cert && !a.routed_by_site {
            out.push(PathBuf::from(format!("{CERTS}/{}", a.subdomain)));
        }
        if a.redirects && !a.routed_by_site {
            out.push(PathBuf::from(format!("{REDIRECTS}/{}", a.subdomain)));
        }
    }
    if a.mirror {
        out.push(PathBuf::from(format!("{MIRRORS}/{}.git", a.name)));
    }
    for v in &a.docker_volumes {
        out.push(PathBuf::from(format!("{VOLUMES}/{v}/_data")));
    }
    out
}

pub fn site_paths(s: &SiteItem) -> Vec<PathBuf> {
    let mut out = vec![
        PathBuf::from(format!("{SITES_AVAILABLE}/site-{}", s.domain)),
        PathBuf::from(format!("{SITES_ENABLED}/site-{}", s.domain)),
    ];
    if s.cert {
        out.push(PathBuf::from(format!("{CERTS}/{}", s.domain)));
    }
    if s.redirects {
        out.push(PathBuf::from(format!("{REDIRECTS}/{}", s.domain)));
    }
    if s.mode == "folder" {
        if let Some(f) = &s.folder_path {
            out.push(PathBuf::from(f));
        }
    }
    out
}

pub fn keypair_paths(k: &KeypairItem) -> Vec<PathBuf> {
    vec![PathBuf::from(format!("{ROOT_SSH}/{}", k.name)), PathBuf::from(format!("{ROOT_SSH}/{}.pub", k.name))]
}

pub fn mail_paths(d: &MailItem) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from(format!("{VMAIL}/{}", d.name))];
    if d.dkim {
        out.push(PathBuf::from(format!("{DKIM_DIR}/{}.default.key", d.name)));
    }
    if d.cert {
        out.push(PathBuf::from(format!("{CERTS}/mail.{}", d.name)));
    }
    out
}

pub fn owned_paths(m: &Manifest) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in &m.mail {
        out.extend(mail_paths(d));
    }
    for a in &m.apps {
        out.extend(app_paths(a));
    }
    for s in &m.sites {
        out.extend(site_paths(s));
    }
    for k in &m.keypairs {
        out.extend(keypair_paths(k));
    }
    out
}

pub fn entry_allowed(entry: &Path, owned: &[PathBuf]) -> bool {
    let Ok(rest) = entry.strip_prefix("fs") else { return false };
    let abs = Path::new("/").join(rest);
    if abs.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
        return false;
    }
    owned.iter().any(|p| abs == *p || abs.starts_with(p) || p.starts_with(&abs))
}

pub fn repo_host(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("git@")?;
    let (host, _) = rest.split_once(':')?;
    (!host.is_empty()).then(|| host.to_string())
}

pub fn rewrite_port(body: &str, old: u16, new: u16) -> String {
    let needle = format!("127.0.0.1:{old}");
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(i) = rest.find(&needle) {
        let after = &rest[i + needle.len()..];
        out.push_str(&rest[..i]);
        if after.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            out.push_str(&needle);
        } else {
            out.push_str(&format!("127.0.0.1:{new}"));
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

pub fn pick_port(want: u16, taken: &BTreeSet<u16>) -> Option<u16> {
    if !taken.contains(&want) {
        return Some(want);
    }
    (3000u16..65000).find(|p| !taken.contains(p))
}

pub fn db_hints(env: &[(String, String)], pg: &[String], maria: &[String]) -> (Vec<String>, Vec<String>) {
    let mut pg_hits = BTreeSet::new();
    let mut maria_hits = BTreeSet::new();
    for (key, value) in env {
        let k = key.to_ascii_uppercase();
        let v = value.trim().trim_matches('"').trim_matches('\'');
        if let Some((scheme, db)) = url_db(v) {
            if scheme.starts_with("postgres") {
                if pg.contains(&db) {
                    pg_hits.insert(db);
                }
            } else if (scheme.starts_with("mysql") || scheme.starts_with("mariadb")) && maria.contains(&db) {
                maria_hits.insert(db);
            }
            continue;
        }
        let names_db = k.ends_with("DATABASE") || k.ends_with("DB_NAME") || k.ends_with("_DB") || k == "PGDATABASE" || k.ends_with("DATABASE_NAME");
        if !names_db {
            continue;
        }
        if k.contains("PG") || k.contains("POSTGRES") {
            if pg.iter().any(|n| n == v) {
                pg_hits.insert(v.to_string());
            }
        } else if k.contains("MYSQL") || k.contains("MARIA") {
            if maria.iter().any(|n| n == v) {
                maria_hits.insert(v.to_string());
            }
        } else {
            if pg.iter().any(|n| n == v) {
                pg_hits.insert(v.to_string());
            }
            if maria.iter().any(|n| n == v) {
                maria_hits.insert(v.to_string());
            }
        }
    }
    (pg_hits.into_iter().collect(), maria_hits.into_iter().collect())
}

fn url_db(v: &str) -> Option<(String, String)> {
    let u = url::Url::parse(v).ok()?;
    let scheme = u.scheme().to_ascii_lowercase();
    if !(scheme.starts_with("postgres") || scheme.starts_with("mysql") || scheme.starts_with("mariadb")) {
        return None;
    }
    let db = u.path().trim_start_matches('/').split('/').next()?.to_string();
    let db = percent_decode(&db);
    (!db.is_empty()).then_some((scheme, db))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppItem {
        AppItem {
            name: name.into(),
            source_dir: format!("/srv/apps/{name}"),
            port: 3000,
            subdomain: format!("{name}.example.com"),
            runtime: "node".into(),
            own_vhost: true,
            cert: true,
            mirror: true,
            ..Default::default()
        }
    }

    fn manifest() -> Manifest {
        Manifest { kind: KIND.into(), format: FORMAT, id: "abcdefghij0123456789".into(), apps: vec![app("shop")], ..Default::default() }
    }

    #[test]
    fn ids_and_names() {
        assert!(is_valid_id("abcdefghij0123456789"));
        assert!(!is_valid_id("ABCDEFGHIJ0123456789"));
        assert!(!is_valid_id("abc"));
        assert!(is_valid_bundle_name("xfer-abcdefghij0123456789"));
        assert!(!is_valid_bundle_name("xfer-../etc/passwd000"));
        assert!(!is_valid_bundle_name("snap-abcdefghij0123456789"));
    }

    #[test]
    fn source_dirs_a_transfer_may_write() {
        for ok in ["", "/srv/apps/shop", "/srv/apps/shop/web", "/var/www/site", "/home/ana/app"] {
            assert!(source_dir_ok(ok), "{ok}");
        }
        for bad in ["/etc", "/etc/cron.d/x", "/srv/apps", "/srv/apps/../../etc", "relative", "/home/ana", "/root/app", "/srv/apps/a\nb", "/srv//apps/x"] {
            assert!(!source_dir_ok(bad), "{bad}");
        }
    }

    #[test]
    fn manifest_checks_refuse_unsafe_items() {
        assert!(check_manifest(&manifest()).is_ok());
        let mut m = manifest();
        m.apps[0].source_dir = "/etc/cron.d".into();
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.apps[0].name = "../x".into();
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.apps.push(app("shop"));
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.apps[0].docker_volumes = vec!["vps-app-other-data".into()];
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.kind = "vps-panel-server-snapshot".into();
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.postgres.push(PgItem { name: "postgres".into(), ..Default::default() });
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.sites.push(SiteItem { domain: "a.example.com".into(), mode: "folder".into(), folder_path: Some("/etc".into()), ..Default::default() });
        assert!(check_manifest(&m).is_err());
    }

    fn mail(name: &str, boxes: &[&str]) -> MailItem {
        MailItem {
            name: name.into(),
            mailboxes: boxes.iter().map(|b| MailboxInfo { email: b.to_string(), quota_mb: 1024 }).collect(),
            dkim: true,
            ..Default::default()
        }
    }

    #[test]
    fn mail_and_login_keys_are_checked() {
        let mut m = manifest();
        m.mail.push(mail("example.org", &["jane@example.org", "a.b+c@example.org"]));
        assert!(check_manifest(&m).is_ok());
        let mut m = manifest();
        m.mail.push(mail("example.org", &["jane@other.org"]));
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.mail.push(mail("example.org", &["../x@example.org"]));
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.mail.push(mail("../etc", &[]));
        assert!(check_manifest(&m).is_err());
        let key = |user: &str, line: &str| SshKeyItem { user: user.into(), fingerprint: "SHA256:x".into(), line: line.into(), ..Default::default() };
        let mut m = manifest();
        m.ssh_keys.push(key("dev", "ssh-ed25519 AAAA laptop"));
        assert!(check_manifest(&m).is_ok());
        let mut m = manifest();
        m.ssh_keys.push(key("../root", "ssh-ed25519 AAAA laptop"));
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.ssh_keys.push(key("dev", "ssh-ed25519 AAAA a\nssh-rsa BBBB b"));
        assert!(check_manifest(&m).is_err());
        let mut m = manifest();
        m.ssh_keys.push(key("dev", "command=\"sh\" ssh-ed25519 AAAA"));
        assert!(check_manifest(&m).is_err());
    }

    #[test]
    fn mail_files_are_owned_by_their_domain() {
        let mut m = manifest();
        m.mail.push(mail("example.org", &["jane@example.org"]));
        let owned = owned_paths(&m);
        assert!(entry_allowed(Path::new("fs/var/vmail/example.org/jane/cur/1.M1:2,S"), &owned));
        assert!(entry_allowed(Path::new("fs/var/lib/rspamd/dkim/example.org.default.key"), &owned));
        assert!(!entry_allowed(Path::new("fs/var/vmail/other.org/jane/cur/1"), &owned));
        assert!(!entry_allowed(Path::new("fs/var/lib/rspamd/dkim/other.org.default.key"), &owned));
        assert!(!entry_allowed(Path::new("fs/etc/vps-panel/certs/mail.example.org/privkey.pem"), &owned));
    }

    #[test]
    fn bundle_entries_only_under_owned_paths() {
        let m = manifest();
        let owned = owned_paths(&m);
        for ok in [
            "fs/srv/apps/shop/server.js",
            "fs/etc/vps-panel/apps/shop.env",
            "fs/etc/systemd/system/vps-app-shop.service",
            "fs/etc/nginx/sites-available/shop.example.com",
            "fs/etc/vps-panel/certs/shop.example.com/fullchain.pem",
            "fs/var/lib/vps-panel-git/shop.git/HEAD",
            "fs/srv",
            "fs/etc",
        ] {
            assert!(entry_allowed(Path::new(ok), &owned), "{ok}");
        }
        for bad in [
            "fs/etc/cron.d/evil",
            "fs/etc/vps-panel/apps/other.env",
            "fs/srv/apps/shop2/x",
            "fs/root/.ssh/authorized_keys",
            "db/x",
            "fs/srv/apps/shop/../../../etc/passwd",
        ] {
            assert!(!entry_allowed(Path::new(bad), &owned), "{bad}");
        }
    }

    #[test]
    fn ports_are_rewritten_exactly() {
        let body = "proxy_pass http://127.0.0.1:3000;\nproxy_pass http://127.0.0.1:30001;\n";
        assert_eq!(rewrite_port(body, 3000, 3004), "proxy_pass http://127.0.0.1:3004;\nproxy_pass http://127.0.0.1:30001;\n");
        let taken: BTreeSet<u16> = [3000, 3001].into_iter().collect();
        assert_eq!(pick_port(3000, &taken), Some(3002));
        assert_eq!(pick_port(4000, &taken), Some(4000));
    }

    #[test]
    fn database_hints_from_env() {
        let env = vec![
            ("DATABASE_URL".to_string(), "postgresql://shop:p%40ss@localhost:5432/shop_db?schema=public".to_string()),
            ("MYSQL_DATABASE".to_string(), "blog".to_string()),
            ("PGDATABASE".to_string(), "other".to_string()),
            ("UNRELATED".to_string(), "shop_db".to_string()),
        ];
        let (pg, maria) = db_hints(&env, &["shop_db".into(), "other".into(), "x".into()], &["blog".into()]);
        assert_eq!(pg, vec!["other".to_string(), "shop_db".to_string()]);
        assert_eq!(maria, vec!["blog".to_string()]);
    }

    #[test]
    fn repo_hosts_and_domains() {
        assert_eq!(repo_host("git@github_shop:me/shop.git").as_deref(), Some("github_shop"));
        assert_eq!(repo_host("https://github.com/me/shop.git"), None);
        assert!(keypair_name_ok("github_shop"));
        assert!(!keypair_name_ok("../id"));
        assert!(volume_name_ok("shop", "vps-app-shop-data"));
        assert!(!volume_name_ok("shop", "vps-app-shopx"));
    }
}
