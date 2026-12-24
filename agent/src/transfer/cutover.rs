use super::source::{keep_grant, write_bundle, Staged};
use super::*;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::handlers::server_reset::{self, DbUserRef, ResetPlan, SshKeyRef};
use crate::ipc::TaskAccepted;
use crate::snapshot::archive;
use crate::snapshot::format::{self as sformat, Index};
use crate::state::AppState;
use axum::extract::State;
use axum::Json;
use mysql_async::prelude::*;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufReader, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const SYNC_PREFIX: &str = "msync";
const MAX_SYNC_FILES: usize = 500_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailSyncExport {
    pub id: String,
    pub passphrase: String,
    pub domains: Vec<String>,
    pub since: i64,
}

pub fn sync_file_wanted(rel: &Path) -> bool {
    let mut comps = Vec::new();
    for c in rel.components() {
        match c {
            std::path::Component::Normal(s) => comps.push(s.to_string_lossy().into_owned()),
            _ => return false,
        }
    }
    let Some(name) = comps.last() else { return false };
    if name == "maildirfolder" {
        return true;
    }
    if comps.len() < 2 || name.starts_with('.') {
        return false;
    }
    matches!(comps[comps.len() - 2].as_str(), "cur" | "new")
}

pub fn message_key(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

fn walk(root: &Path, dir: &Path, since: i64, out: &mut Vec<(PathBuf, u64)>) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name() == "cur");
    for e in entries {
        let p = e.path();
        let m = match e.metadata() {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if p.strip_prefix(root).is_ok_and(sync_file_wanted) {
                    out.push((p, 0));
                }
                continue;
            }
            Err(err) => return Err(err),
        };
        if m.is_dir() {
            if p.file_name().is_some_and(|n| n == "tmp") {
                continue;
            }
            walk(root, &p, since, out)?;
        } else if m.is_file() {
            let Ok(rel) = p.strip_prefix(root) else { continue };
            if !sync_file_wanted(rel) {
                continue;
            }
            if m.ctime().max(m.mtime()) >= since || rel.file_name().is_some_and(|n| n == "maildirfolder") {
                out.push((p.clone(), m.len()));
                if out.len() > MAX_SYNC_FILES {
                    return Err(std::io::Error::other("too many new messages for one sync"));
                }
            }
        }
    }
    Ok(())
}

pub async fn mailsync_export(State(state): State<AppState>, Json(req): Json<MailSyncExport>) -> AgentResult<Json<TaskAccepted>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    sformat::check_passphrase(&req.passphrase).map_err(AgentError::Invalid)?;
    if req.domains.is_empty() || req.domains.len() > 200 {
        return Err(AgentError::Invalid("name 1 to 200 mail domains".into()));
    }
    if req.since <= 0 {
        return Err(AgentError::Invalid("since is not a time".into()));
    }
    let here: BTreeSet<String> = super::source::mail_domains(&state).await?.into_iter().map(|d| d.1).collect();
    for d in &req.domains {
        if !crate::validate::is_safe_subdomain(d) || !here.contains(d) {
            return Err(AgentError::Invalid(format!("{d} is not a mail domain on this server")));
        }
    }
    super::source::refuse_overlap(&state)?;
    let name = bundle_name(&req.id);
    if Path::new(OUT_DIR).join(bundle_file(&name)).exists() {
        return Err(AgentError::Conflict("this sync was packed already".into()));
    }
    crate::snapshot::export::ensure_private_dir(Path::new(OUT_DIR)).await?;
    let task = state.tasks.create_alone(&format!("transfers.mailsync:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let staging = Path::new(OUT_DIR).join(format!(".staging-{}", req.id));
        let r = run_mailsync_export(&state, &req, &staging, &task).await;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        match r {
            Ok(()) => task.finish(true),
            Err(e) => {
                let _ = tokio::fs::remove_file(Path::new(OUT_DIR).join(format!("{}.part", bundle_file(&name)))).await;
                task.log(format!("the mail was not packed: {e}"));
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

fn copy_message(root: &Path, file: &Path, to: &Path) -> std::io::Result<Option<String>> {
    let mut from = file.to_path_buf();
    for _ in 0..5 {
        let rel = from.strip_prefix(root).unwrap_or(&from).to_path_buf();
        let dst = to.join(&rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::copy(&from, &dst) {
            Ok(_) => return Ok(Some(rel.to_string_lossy().into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(std::io::Error::other(format!("{} could not be read: {e}", from.display()))),
        }
        match renamed_message(file) {
            Some(p) => from = p,
            None => return Ok(None),
        }
    }
    Err(std::io::Error::other(format!("{} keeps being renamed while it is copied", file.display())))
}

fn renamed_message(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_string_lossy().into_owned();
    let folder = file.parent()?.parent()?;
    ["cur", "new"].iter().find_map(|sub| {
        std::fs::read_dir(folder.join(sub))
            .ok()?
            .flatten()
            .find(|e| message_key(&e.file_name().to_string_lossy()) == message_key(&name))
            .map(|e| e.path())
    })
}

async fn run_mailsync_export(state: &AppState, req: &MailSyncExport, staging: &Path, task: &crate::ipc::tasks::TaskHandle) -> AgentResult<()> {
    crate::snapshot::export::ensure_private_dir(staging).await?;
    let mut m = Manifest {
        kind: KIND.into(),
        format: FORMAT,
        id: req.id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        panel: crate::snapshot::inventory::panel_info().await,
        source: crate::snapshot::inventory::source(state).await,
        platform: crate::snapshot::inventory::gather_platform().await,
        sync_since: Some(req.since),
        ..Default::default()
    };
    let mut staged = Vec::new();
    for d in &req.domains {
        let root = PathBuf::from(format!("{VMAIL}/{d}"));
        let since = req.since;
        let r2 = root.clone();
        let files = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            if r2.is_dir() {
                walk(&r2, &r2, since, &mut out)?;
            }
            Ok::<_, std::io::Error>(out)
        })
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("walk: {e}")))??;
        let mut bytes = 0;
        let mut copied = BTreeSet::new();
        let mut gone = 0;
        for (p, len) in &files {
            let Some(rel) = copy_message(&root, p, &staging.join(d))? else {
                gone += 1;
                continue;
            };
            if !copied.insert(rel.clone()) {
                continue;
            }
            bytes += len;
            staged.push(Staged { path: staging.join(d).join(&rel), archive_path: format!("{SYNC_PREFIX}/{d}/{rel}") });
        }
        let gone = if gone > 0 { format!(", {gone} deleted while copying") } else { String::new() };
        task.log(format!("{d}: {} file(s), {} changed since the transfer{gone}", copied.len(), crate::snapshot::export::human(bytes)));
        m.total_bytes += bytes;
        m.mail.push(MailItem { name: d.clone(), bytes, ..Default::default() });
    }
    check_manifest(&m).map_err(AgentError::Invalid)?;
    let name = bundle_name(&m.id);
    let final_path = Path::new(OUT_DIR).join(bundle_file(&name));
    let part = Path::new(OUT_DIR).join(format!("{}.part", bundle_file(&name)));
    let manifest = m.clone();
    let pass = req.passphrase.clone();
    let staging_dir = staging.to_path_buf();
    let part2 = part.clone();
    let (size, sha256) = tokio::task::spawn_blocking(move || write_bundle(&part2, &manifest, &pass, &staged, &[], &staging_dir, &|_| {}))
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("pack: {e}")))??;
    tokio::fs::rename(&part, &final_path).await?;
    let sidecar = sformat::Sidecar {
        name: name.clone(),
        kind: KIND.into(),
        format: FORMAT,
        size,
        sha256: sha256.clone(),
        created_at: m.created_at.clone(),
        panel_commit: m.panel.commit.clone(),
        origin: "local".into(),
        ..Default::default()
    };
    crate::fs_atomic::write(
        &Path::new(OUT_DIR).join(format!("{name}.json")),
        &serde_json::to_vec_pretty(&sidecar).unwrap_or_default(),
        0o600,
    )
    .await?;
    task.log(format!("packed {name}: {}", crate::snapshot::export::human(size)));
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailSyncImport {
    pub id: String,
    pub passphrase: String,
}

pub async fn mailsync_import(State(state): State<AppState>, Json(req): Json<MailSyncImport>) -> AgentResult<Json<TaskAccepted>> {
    if !is_valid_id(&req.id) {
        return Err(AgentError::Invalid("not a transfer id".into()));
    }
    let m = super::target::read_manifest(&req.id, &req.passphrase).await?;
    if m.sync_since.is_none() {
        return Err(AgentError::Invalid("this is not a mail sync".into()));
    }
    let here: BTreeSet<String> = super::source::mail_domains(&state).await?.into_iter().map(|d| d.1).collect();
    for d in &m.mail {
        if !here.contains(&d.name) {
            return Err(AgentError::Conflict(format!("{} is not a mail domain on this server", d.name)));
        }
    }
    super::source::refuse_overlap(&state)?;
    let task = state.tasks.create_alone(&format!("transfers.mailsync-import:{}", req.id), &["backups.", "snapshots.", "transfers.", crate::handlers::server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let bundle = Path::new(IN_DIR).join(bundle_file(&bundle_name(&req.id)));
        let dir = PathBuf::from(format!("{STAGE_DIR}/{}-msync", req.id));
        let domains: BTreeSet<String> = m.mail.iter().map(|d| d.name.clone()).collect();
        let pass = req.passphrase.clone();
        let (b2, d2) = (bundle.clone(), dir.clone());
        let r = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&d2);
            std::fs::create_dir_all(&d2)?;
            std::fs::set_permissions(&d2, std::fs::Permissions::from_mode(0o700))?;
            let files = unpack_sync(&b2, &pass, &d2)?;
            place_sync(&d2, &files, &domains)
        })
        .await
        .map_err(|e| AgentError::Other(anyhow::anyhow!("mail sync: {e}")))
        .and_then(|r| r);
        let _ = tokio::fs::remove_dir_all(&dir).await;
        match r {
            Ok((added, skipped)) => {
                let _ = tokio::fs::remove_file(&bundle).await;
                let _ = tokio::fs::remove_file(Path::new(IN_DIR).join(format!("{}.json", bundle_name(&req.id)))).await;
                task.log(format!("mail sync finished: {added} new message file(s) added, {skipped} were here already"));
                task.finish(true);
            }
            Err(e) => {
                task.log(format!("mail sync failed: {e}"));
                task.finish(false);
            }
        }
    });
    Ok(Json(TaskAccepted { task_id }))
}

fn unpack_sync(bundle: &Path, passphrase: &str, dir: &Path) -> AgentResult<Vec<String>> {
    let f = std::fs::File::open(bundle)?;
    let mut ar = archive::open(BufReader::with_capacity(256 * 1024, f), passphrase).map_err(super::target::open_error)?;
    ar.set_preserve_permissions(false);
    ar.set_preserve_ownerships(false);
    ar.set_unpack_xattrs(false);
    let mut index: Option<Index> = None;
    let mut files = Vec::new();
    let mut first = true;
    for entry in ar.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().into_owned();
        if first {
            first = false;
            if name != sformat::MANIFEST {
                return Err(AgentError::Invalid("not a mail sync (no manifest first)".into()));
            }
            continue;
        }
        if name == sformat::INDEX {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            index = serde_json::from_str(&text).ok();
            continue;
        }
        let ok = name.starts_with(&format!("{SYNC_PREFIX}/")) && entry.header().entry_type().is_file() && !name.contains("..");
        if !ok {
            return Err(AgentError::Invalid(format!("the mail sync holds something that is not a message file: {name}")));
        }
        if !entry.unpack_in(dir)? {
            return Err(AgentError::Invalid(format!("the mail sync holds a path outside its folder: {name}")));
        }
        files.push(name);
    }
    let index = index.filter(|i| i.completed).ok_or_else(|| AgentError::Invalid("the mail sync is incomplete".into()))?;
    for f in &files {
        let want = index.entries.get(f).ok_or_else(|| AgentError::Invalid(format!("{f} has no checksum")))?;
        if sformat::hash_file(&dir.join(f))?.sha256 != want.sha256 {
            return Err(AgentError::Invalid(format!("{f} does not match its checksum: the sync is damaged")));
        }
    }
    Ok(files)
}

fn known_messages(folder: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    for sub in ["cur", "new"] {
        if let Ok(rd) = std::fs::read_dir(folder.join(sub)) {
            for e in rd.flatten() {
                out.insert(message_key(&e.file_name().to_string_lossy()).to_string());
            }
        }
    }
    out
}

fn place_sync(dir: &Path, files: &[String], domains: &BTreeSet<String>) -> AgentResult<(usize, usize)> {
    let uid = nix::unistd::User::from_name("vmail").ok().flatten().map(|u| u.uid);
    let gid = nix::unistd::Group::from_name("vmail").ok().flatten().map(|g| g.gid);
    let mut known: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let (mut added, mut skipped) = (0, 0);
    for f in files {
        let rest = &f[SYNC_PREFIX.len() + 1..];
        let Some((domain, rel)) = rest.split_once('/') else { continue };
        if !domains.contains(domain) || !sync_file_wanted(Path::new(rel)) {
            return Err(AgentError::Invalid(format!("{f} does not belong to a synced mail domain")));
        }
        let root = PathBuf::from(format!("{VMAIL}/{domain}"));
        let dst = root.join(rel);
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if dst.exists() {
            skipped += 1;
            continue;
        }
        if name != "maildirfolder" {
            let folder = dst.parent().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_else(|| root.clone());
            let set = known.entry(folder.clone()).or_insert_with(|| known_messages(&folder));
            if !set.insert(message_key(&name).to_string()) {
                skipped += 1;
                continue;
            }
        }
        let mut made = Vec::new();
        let mut p = dst.parent().map(Path::to_path_buf);
        while let Some(d) = p {
            if d.exists() || d == Path::new(VMAIL) {
                break;
            }
            made.push(d.clone());
            p = d.parent().map(Path::to_path_buf);
        }
        for d in made.iter().rev() {
            std::fs::create_dir(d)?;
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))?;
            let _ = nix::unistd::chown(d, uid, gid);
        }
        let src = dir.join(f);
        if std::fs::rename(&src, &dst).is_err() {
            std::fs::copy(&src, &dst)?;
        }
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600))?;
        let _ = nix::unistd::chown(&dst, uid, gid);
        added += 1;
    }
    Ok((added, skipped))
}

pub async fn remove(State(state): State<AppState>, Json(m): Json<Manifest>) -> AgentResult<Json<TaskAccepted>> {
    check_manifest(&m).map_err(AgentError::Invalid)?;
    if m.sync_since.is_some() {
        return Err(AgentError::Invalid("a mail sync has nothing to remove".into()));
    }
    if state.tasks.live_task_id(server_reset::TASK_KIND).is_some() || state.tasks.any_live_with_prefix("transfers.") {
        return Err(AgentError::Conflict("a reset or another transfer step is running; wait for it to finish".into()));
    }
    let task = state.tasks.create_alone(&format!("transfers.remove:{}", m.id), &["transfers.", server_reset::TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let log = |line: String| task.log(line);
        let failed = Box::pin(run_remove(&state, &m, &log)).await;
        if failed == 0 {
            task.log("Removed from this server: every transferred item is gone here.".to_string());
        } else {
            task.log(format!("Finished with {failed} item(s) not removed; see the lines marked FAILED or kept."));
        }
        task.finish(failed == 0);
    });
    Ok(Json(TaskAccepted { task_id }))
}

async fn removable_accounts(state: &AppState, m: &Manifest) -> (Vec<DbUserRef>, Vec<String>) {
    let dbs: BTreeSet<String> = m.mariadb.iter().map(|d| d.name.clone()).collect();
    let mut keep = Vec::new();
    let mut out = Vec::new();
    let Ok(mut conn) = state.mariadb.pool().get_conn().await else { return (out, keep) };
    let mut seen = BTreeSet::new();
    for acc in m.mariadb.iter().flat_map(|d| d.accounts.iter()) {
        if !seen.insert(acc.clone()) {
            continue;
        }
        let Some((user, host)) = acc.rsplit_once('@') else { continue };
        let account = crate::handlers::databases::quote_account(user, host);
        let grants: Vec<String> = conn.query(format!("SHOW GRANTS FOR {account}")).await.unwrap_or_default();
        let only_moved = !grants.is_empty()
            && grants.iter().all(|g| keep_grant(g, &dbs) || g.to_ascii_uppercase().starts_with("GRANT PROXY"));
        if only_moved {
            out.push(DbUserRef { user: user.to_string(), host: Some(host.to_string()) });
        } else {
            keep.push(format!("kept    MariaDB account {acc}: it has access to databases that stay here"));
        }
    }
    (out, keep)
}

async fn alias_ids(state: &AppState, domains: &[String]) -> Vec<u32> {
    let Ok(mut conn) = crate::handlers::mail::mail_conn(state).await else { return Vec::new() };
    let mut out = Vec::new();
    for d in domains {
        let ids: Vec<u32> = conn
            .exec("SELECT a.id FROM virtual_aliases a JOIN virtual_domains d ON a.domain_id = d.id WHERE d.name = ?", (d,))
            .await
            .unwrap_or_default();
        out.extend(ids);
    }
    out
}

pub fn plan_for(m: &Manifest) -> ResetPlan {
    ResetPlan {
        apps: m.apps.iter().map(|a| a.name.clone()).collect(),
        apps_wipe_data: true,
        sites: m.sites.iter().map(|s| s.domain.clone()).collect(),
        mailboxes: m.mail.iter().flat_map(|d| d.mailboxes.iter().map(|b| b.email.clone())).collect(),
        dns_zones: m.zones.iter().map(|z| z.name.clone()).collect(),
        mariadb_databases: m.mariadb.iter().map(|d| d.name.clone()).collect(),
        pg_databases: m.postgres.iter().map(|d| d.name.clone()).collect(),
        ssh_keys: m.ssh_keys.iter().map(|k| SshKeyRef { user: k.user.clone(), fingerprint: k.fingerprint.clone() }).collect(),
        ..Default::default()
    }
}

async fn run_remove(state: &AppState, m: &Manifest, log: &(dyn Fn(String) + Sync)) -> usize {
    let mut plan = plan_for(m);
    let domains: Vec<String> = m.mail.iter().map(|d| d.name.clone()).collect();
    plan.mail_aliases = alias_ids(state, &domains).await;
    let (accounts, kept) = removable_accounts(state, m).await;
    plan.mariadb_users = accounts;
    let mut failed = Box::pin(server_reset::run(state, &plan, log)).await;
    for k in kept {
        log(k);
    }
    let roles: BTreeSet<String> = m.postgres.iter().flat_map(|d| d.roles.iter().cloned()).collect();
    if !roles.is_empty() {
        log(format!("== PostgreSQL roles ({})", roles.len()));
    }
    for r in roles {
        if r == "postgres" || r.is_empty() {
            continue;
        }
        let sql = format!("DROP ROLE IF EXISTS \"{}\";", r.replace('"', "\"\""));
        match crate::handlers::postgres::psql_exec(&sql).await {
            Ok(()) => log(format!("ok      role {r}")),
            Err(_) => log(format!("kept    role {r}: it still owns or may use something that stays here")),
        }
    }
    if !m.mail.is_empty() {
        log(format!("== Mail domains ({})", m.mail.len()));
        failed += remove_mail(state, m, log).await;
    }
    let pairs: Vec<&KeypairItem> = m.keypairs.iter().collect();
    if !pairs.is_empty() {
        log(format!("== Key pairs ({})", pairs.len()));
        failed += remove_keypairs(state, &pairs, log).await;
    }
    failed
}

async fn remove_mail(state: &AppState, m: &Manifest, log: &(dyn Fn(String) + Sync)) -> usize {
    let mut failed = 0;
    let mut conn = match crate::handlers::mail::mail_conn(state).await {
        Ok(c) => c,
        Err(e) => {
            log(format!("FAILED  mail domains: {e}"));
            return m.mail.len();
        }
    };
    for d in &m.mail {
        let left: Option<i64> = conn
            .exec_first(
                "SELECT (SELECT COUNT(*) FROM virtual_users u WHERE u.domain_id = d.id) + (SELECT COUNT(*) FROM virtual_aliases a WHERE a.domain_id = d.id) FROM virtual_domains d WHERE d.name = ?",
                (&d.name,),
            )
            .await
            .ok()
            .flatten();
        match left {
            Some(n) if n > 0 => {
                failed += 1;
                log(format!("FAILED  mail domain {}: {n} mailbox(es) or forwarder(s) are still here", d.name));
                continue;
            }
            Some(_) => {
                if let Err(e) = conn.exec_drop("DELETE FROM virtual_domains WHERE name = ?", (&d.name,)).await {
                    failed += 1;
                    log(format!("FAILED  mail domain {}: {e}", d.name));
                    continue;
                }
            }
            None => {}
        }
        let mut paths = mail_paths(&MailItem { dkim: true, cert: true, ..d.clone() });
        paths.push(PathBuf::from(format!("{SITES_ENABLED}/mail.{}", d.name)));
        paths.push(PathBuf::from(format!("{SITES_AVAILABLE}/mail.{}", d.name)));
        for p in paths {
            let r = match tokio::fs::symlink_metadata(&p).await {
                Ok(md) if md.is_dir() => tokio::fs::remove_dir_all(&p).await,
                Ok(_) => tokio::fs::remove_file(&p).await,
                Err(_) => Ok(()),
            };
            if let Err(e) = r {
                log(format!("        {}: {e}", p.display()));
            }
        }
        log(format!("ok      mail domain {} (with its mail, DKIM key and mail certificate)", d.name));
    }
    let _ = crate::handlers::ssl::regenerate_mail_sni(state).await;
    let _ = exec::run("systemctl", ["reload", "postfix"]).await;
    let _ = exec::run("systemctl", ["reload", "dovecot"]).await;
    if crate::handlers::nginx::test_config().await.is_ok() {
        let _ = exec::run("systemctl", ["reload", "nginx"]).await;
    }
    failed
}

fn apps_using(state: &AppState) -> BTreeMap<String, Vec<String>> {
    let names: Vec<String> = state
        .panel_db
        .with(|c| {
            let mut st = c.prepare("SELECT name FROM apps")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect()
        })
        .unwrap_or_default();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in names {
        if let Some(h) = crate::handlers::apps::stored_repo_url(state, &n).as_deref().and_then(repo_host) {
            out.entry(h).or_default().push(n);
        }
    }
    out
}

async fn remove_keypairs(state: &AppState, pairs: &[&KeypairItem], log: &(dyn Fn(String) + Sync)) -> usize {
    let using = apps_using(state);
    let cfg_path = PathBuf::from(format!("{ROOT_SSH}/config"));
    let cfg = tokio::fs::read_to_string(&cfg_path).await.unwrap_or_default();
    let mut out = cfg.clone();
    let mut failed = 0;
    for k in pairs {
        if !keypair_name_ok(&k.name) {
            continue;
        }
        if let Some(apps) = using.get(&k.name) {
            log(format!("kept    key pair {}: app(s) {} here still clone with it", k.name, apps.join(", ")));
            continue;
        }
        let mut ok = true;
        for p in [format!("{ROOT_SSH}/{}", k.name), format!("{ROOT_SSH}/{}.pub", k.name)] {
            if let Err(e) = tokio::fs::remove_file(&p).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    ok = false;
                    log(format!("FAILED  {p}: {e}"));
                }
            }
        }
        for b in crate::snapshot::import::host_blocks(&cfg) {
            if b.lines().next().is_some_and(|l| l.split_whitespace().skip(1).collect::<Vec<_>>() == [k.name.as_str()]) {
                out = out.replace(&b, "");
            }
        }
        if ok {
            log(format!("ok      key pair {}", k.name));
        } else {
            failed += 1;
        }
    }
    if out != cfg {
        let _ = crate::fs_atomic::write(&cfg_path, out.as_bytes(), 0o600).await;
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_message_files_sync() {
        assert!(sync_file_wanted(Path::new("info/cur/1700.M1P2.host:2,S")));
        assert!(sync_file_wanted(Path::new("info/.Sent/new/1700.M1P2.host")));
        assert!(sync_file_wanted(Path::new("info/.Sent/maildirfolder")));
        assert!(!sync_file_wanted(Path::new("info/dovecot.index")));
        assert!(!sync_file_wanted(Path::new("info/dovecot-uidlist")));
        assert!(!sync_file_wanted(Path::new("info/tmp/123")));
        assert!(!sync_file_wanted(Path::new("info/cur/../../etc/passwd")));
        assert!(!sync_file_wanted(Path::new("/etc/cur/x")));
    }

    #[test]
    fn a_message_read_while_it_is_copied_is_still_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("example.com");
        for d in ["ana/new", "ana/cur"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("ana/new/1.M1.host"), "one").unwrap();
        std::fs::write(root.join("ana/new/2.M2.host"), "two").unwrap();
        std::fs::write(root.join("ana/new/3.M3.host"), "three").unwrap();
        let mut files = Vec::new();
        walk(&root, &root, 1, &mut files).unwrap();
        assert_eq!(files.len(), 3);
        std::fs::rename(root.join("ana/new/1.M1.host"), root.join("ana/cur/1.M1.host:2,S")).unwrap();
        std::fs::remove_file(root.join("ana/new/2.M2.host")).unwrap();
        let to = tmp.path().join("out");
        let copy = |name: &str| copy_message(&root, &root.join(name), &to).unwrap();
        assert_eq!(copy("ana/new/1.M1.host").as_deref(), Some("ana/cur/1.M1.host:2,S"));
        assert_eq!(copy("ana/new/2.M2.host"), None);
        assert_eq!(copy("ana/new/3.M3.host").as_deref(), Some("ana/new/3.M3.host"));
        assert_eq!(std::fs::read_to_string(to.join("ana/cur/1.M1.host:2,S")).unwrap(), "one");
    }

    #[test]
    fn a_message_is_known_whatever_its_flags() {
        assert_eq!(message_key("1700.M1P2.host:2,S"), "1700.M1P2.host");
        assert_eq!(message_key("1700.M1P2.host"), "1700.M1P2.host");
    }

    #[test]
    fn remove_plan_covers_the_transferred_items() {
        let m = Manifest {
            apps: vec![AppItem { name: "shop".into(), ..Default::default() }],
            sites: vec![SiteItem { domain: "www.example.com".into(), ..Default::default() }],
            zones: vec![ZoneItem { name: "example.com".into(), ..Default::default() }],
            postgres: vec![PgItem { name: "shop_db".into(), ..Default::default() }],
            mariadb: vec![MariaItem { name: "blog".into(), ..Default::default() }],
            mail: vec![MailItem {
                name: "example.com".into(),
                mailboxes: vec![MailboxInfo { email: "info@example.com".into(), quota_mb: 0 }],
                ..Default::default()
            }],
            ssh_keys: vec![SshKeyItem { user: "root".into(), fingerprint: "SHA256:x".into(), ..Default::default() }],
            ..Default::default()
        };
        let p = plan_for(&m);
        assert_eq!(p.apps, ["shop"]);
        assert!(p.apps_wipe_data);
        assert_eq!(p.sites, ["www.example.com"]);
        assert_eq!(p.dns_zones, ["example.com"]);
        assert_eq!(p.pg_databases, ["shop_db"]);
        assert_eq!(p.mariadb_databases, ["blog"]);
        assert_eq!(p.mailboxes, ["info@example.com"]);
        assert_eq!(p.ssh_keys.len(), 1);
        assert!(p.cron_jobs.is_empty() && p.quick_installs.is_empty() && !p.backups && !p.drive);
    }
}
