use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::firewall::SshPortRules;
use crate::ipc::OkResponse;
use axum::{
    extract::{Path, Query},
    Json,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::fs;

const SSHD_CONFIG_PATH: &str = "/etc/ssh/sshd_config";
const PANEL_DROPIN_PATH: &str = "/etc/ssh/sshd_config.d/00-vps-panel.conf";
const DROPIN_HEADER: &str = "# Managed by vps-panel (Settings > SSH server). Sorts first in\n\
                             # sshd_config.d, so these values win over the other files.\n";
const SSHD_JAIL_PORT_PATH: &str = "/etc/fail2ban/jail.d/zzz-vps-panel-sshd-port.conf";
const NO_SHELL: &str = "The panel terminal would still work.";

static KEY_FILES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn lock_key_files() -> tokio::sync::MutexGuard<'static, ()> {
    KEY_FILES.lock().await
}

const ROOT_LOGIN_MODES: [&str; 4] = ["yes", "prohibit-password", "forced-commands-only", "no"];

#[derive(Serialize)]
pub struct SshServerConfig {
    pub port: u16,
    pub idle_timeout_minutes: u32,
    pub password_auth: bool,
    pub permit_root_login: String,
}

#[derive(Deserialize)]
pub struct SshServerConfigUpdate {
    pub port: Option<u16>,
    pub idle_timeout_minutes: Option<u32>,
    pub password_auth: Option<bool>,
    pub permit_root_login: Option<String>,
    #[serde(default)]
    pub force: bool,
}

struct Effective {
    ports: Vec<u16>,
    idle_timeout_minutes: u32,
    password_auth: bool,
    kbd_interactive: bool,
    keys_on: bool,
    permit_root_login: String,
    authorized_keys_files: Vec<String>,
    allow_users: Vec<String>,
    deny_users: Vec<String>,
    allow_groups: Vec<String>,
    deny_groups: Vec<String>,
}

impl Effective {
    fn login_policy(&self) -> LoginPolicy {
        LoginPolicy {
            passwords: self.password_auth || self.kbd_interactive,
            keys: self.keys_on,
            root_login: self.permit_root_login.clone(),
        }
    }
}

pub async fn config_get() -> AgentResult<Json<SshServerConfig>> {
    let e = effective_config().await?;
    Ok(Json(SshServerConfig {
        port: e.ports.first().copied().unwrap_or(22),
        idle_timeout_minutes: e.idle_timeout_minutes,
        password_auth: e.password_auth || e.kbd_interactive,
        permit_root_login: e.permit_root_login,
    }))
}

pub(crate) async fn effective_ports() -> Vec<u16> {
    let mut ports = effective_config().await.map(|e| e.ports).unwrap_or_default();
    for p in socket_ports().await {
        if !ports.contains(&p) {
            ports.push(p);
        }
    }
    if ports.is_empty() {
        ports.push(22);
    }
    ports
}

async fn socket_ports() -> Vec<u16> {
    if exec::run("systemctl", ["is-active", "--quiet", "ssh.socket"]).await.is_err() {
        return Vec::new();
    }
    exec::run("systemctl", ["show", "ssh.socket", "-p", "Listen"])
        .await
        .map(|o| parse_socket_ports(&o.stdout))
        .unwrap_or_default()
}

fn parse_socket_ports(out: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for line in out.lines() {
        let port = line
            .trim()
            .strip_suffix(" (Stream)")
            .and_then(|l| l.rsplit_once(':'))
            .and_then(|(_, p)| p.parse::<u16>().ok());
        if let Some(p) = port {
            if !ports.contains(&p) {
                ports.push(p);
            }
        }
    }
    ports
}

async fn effective_config() -> AgentResult<Effective> {
    let _ = fs_atomic::ensure_dir(std::path::Path::new("/run/sshd"), 0o755).await;
    let out = exec::run("sshd", ["-T"])
        .await
        .map_err(|e| AgentError::Invalid(format!("could not read the sshd config (sshd -T): {e}")))?;
    Ok(parse_effective(&out.stdout))
}

fn dump_values<'a>(dump: &'a str, key: &str) -> Vec<&'a str> {
    dump.lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.trim())
        .collect()
}

fn parse_effective(dump: &str) -> Effective {
    let first = |key: &str| {
        dump_values(dump, key)
            .first()
            .map(|v| v.to_ascii_lowercase())
    };
    let words = |key: &str| -> Vec<String> {
        dump_values(dump, key)
            .iter()
            .flat_map(|v| v.split_whitespace())
            .map(str::to_string)
            .collect()
    };
    let permit_root_login = match first("permitrootlogin").as_deref() {
        None | Some("without-password") => "prohibit-password".to_string(),
        Some(v) => v.to_string(),
    };
    Effective {
        ports: dump_values(dump, "port")
            .iter()
            .filter_map(|v| v.parse().ok())
            .collect(),
        idle_timeout_minutes: session_timeout_minutes(&dump_values(dump, "channeltimeout")),
        password_auth: first("passwordauthentication").as_deref() != Some("no"),
        kbd_interactive: first("kbdinteractiveauthentication").as_deref() != Some("no"),
        keys_on: first("pubkeyauthentication").as_deref() != Some("no"),
        permit_root_login,
        authorized_keys_files: words("authorizedkeysfile"),
        allow_users: words("allowusers"),
        deny_users: words("denyusers"),
        allow_groups: words("allowgroups"),
        deny_groups: words("denygroups"),
    }
}

#[derive(Clone, PartialEq)]
struct LoginPolicy {
    passwords: bool,
    keys: bool,
    root_login: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Way {
    No,
    Maybe,
    Yes,
}

#[derive(Clone)]
struct LoginAccount {
    name: String,
    uid: u32,
    has_password: bool,
    key: Way,
    allowed: Way,
}

fn can_log_in(a: &LoginAccount, policy: &LoginPolicy) -> Way {
    let by_key = if policy.keys { a.key } else { Way::No };
    let by_password = if policy.passwords && a.has_password { Way::Yes } else { Way::No };
    let way = match (a.uid, policy.root_login.as_str()) {
        (1.., _) | (0, "yes") => by_key.max(by_password),
        (0, "prohibit-password") => by_key,
        _ => Way::No,
    };
    way.min(a.allowed)
}

fn best_way(accounts: &[LoginAccount], policy: &LoginPolicy) -> Way {
    accounts.iter().map(|a| can_log_in(a, policy)).max().unwrap_or(Way::No)
}

fn unsure_way(advice: &str) -> String {
    format!(
        "you may not be able to log in over SSH after this change: the only keys left are limited to \
         some addresses or are kept on this server itself. {advice} {NO_SHELL}"
    )
}

fn lockout_reason(
    before: &LoginPolicy,
    after: &LoginPolicy,
    accounts: &[LoginAccount],
) -> Option<String> {
    let left = best_way(accounts, after);
    if before == after || left >= best_way(accounts, before) {
        return None;
    }
    if left == Way::Maybe {
        return Some(unsure_way("Add the SSH key of your own computer first."));
    }
    let why = if !after.passwords {
        "password login would be off and no account that may log in has a key in authorized_keys"
    } else if after.root_login == "prohibit-password" {
        "root would need a key and has none in authorized_keys, and no other account has a \
         password or a key"
    } else {
        "root could no longer log in, and no other account has a password or a key"
    };
    Some(format!(
        "nobody could log in over SSH after this change: {why}. Add an SSH key first. {NO_SHELL}"
    ))
}

async fn key_lockout_reason(user: &str, path: &std::path::Path, new_keys: &str) -> Option<String> {
    let cfg = effective_config().await.ok()?;
    let policy = cfg.login_policy();
    let before = login_accounts(&cfg).await;
    let mut after = before.clone();
    for (name, _, home, _) in read_login_accounts().await.into_iter().filter(|(name, ..)| name == user) {
        let mut files = authorized_keys_files(&cfg.authorized_keys_files, &name, &home);
        let in_use = files.iter().any(|f| f == path);
        files.retain(|f| f != path);
        let here = scan_pub_files(&home.join(".ssh")).await;
        let written = if in_use { key_way(new_keys, &here).await } else { Way::No };
        let key = written.max(login_key(&files, &here).await);
        after.iter_mut().filter(|a| a.name == name).for_each(|a| a.key = key);
    }
    let left = best_way(&after, &policy);
    if left >= best_way(&before, &policy) {
        return None;
    }
    let advice = format!(
        "Add another SSH key first{}.",
        if policy.passwords { "" } else { ", or turn password login on" }
    );
    if left == Way::Maybe {
        return Some(unsure_way(&advice));
    }
    Some(format!(
        "nobody could log in over SSH after this change: it takes away the last key that opens a shell for {user}, \
         and no other account has a key{}. {advice} {NO_SHELL}",
        if policy.passwords { " or a password" } else { ", and password login is off" },
    ))
}

pub(crate) async fn user_removal_lockout_reason(user: &str) -> Option<String> {
    let cfg = effective_config().await.ok()?;
    let policy = cfg.login_policy();
    let before = login_accounts(&cfg).await;
    let after: Vec<LoginAccount> = before.iter().filter(|a| a.name != user).cloned().collect();
    let left = best_way(&after, &policy);
    if left >= best_way(&before, &policy) {
        return None;
    }
    if left == Way::Maybe {
        return Some(unsure_way("Give another account an SSH key first."));
    }
    Some(format!(
        "nobody could log in over SSH after this change: {user} is the last account that can. \
         Give root or another account an SSH key first. {NO_SHELL}"
    ))
}

async fn read_login_accounts() -> Vec<(String, u32, PathBuf, bool)> {
    let passwd = fs::read_to_string("/etc/passwd").await.unwrap_or_default();
    let shadow = fs::read_to_string("/etc/shadow").await.unwrap_or_default();
    parse_login_accounts(&passwd, &shadow)
}

fn matches_pattern(pattern: &str, text: &str) -> bool {
    let (mut p, mut t) = (pattern.chars(), text.chars());
    match p.next() {
        None => text.is_empty(),
        Some('*') => {
            let rest = p.as_str();
            text.char_indices().any(|(i, _)| matches_pattern(rest, &text[i..])) || matches_pattern(rest, "")
        }
        Some(c) => t.next().is_some_and(|x| c == '?' || c == x) && matches_pattern(p.as_str(), t.as_str()),
    }
}

fn allowed_by_rules(cfg: &Effective, name: &str, groups: &[String]) -> Way {
    let by_user = |rules: &[String]| {
        let one = |rule: &String| match rule.rsplit_once('@') {
            Some((user, host)) if matches_pattern(user, name) => {
                if host == "*" { Way::Yes } else { Way::Maybe }
            }
            None if matches_pattern(rule, name) => Way::Yes,
            _ => Way::No,
        };
        rules.iter().map(one).max().unwrap_or(Way::No)
    };
    let by_group = |rules: &[String]| rules.iter().any(|r| groups.iter().any(|g| matches_pattern(r, g)));
    let mut way = match by_user(&cfg.deny_users) {
        Way::Yes => Way::No,
        Way::Maybe => Way::Maybe,
        Way::No => Way::Yes,
    };
    if !cfg.allow_users.is_empty() {
        way = way.min(by_user(&cfg.allow_users));
    }
    if by_group(&cfg.deny_groups) || (!cfg.allow_groups.is_empty() && !by_group(&cfg.allow_groups)) {
        way = Way::No;
    }
    way
}

fn parse_login_accounts(passwd: &str, shadow: &str) -> Vec<(String, u32, PathBuf, bool)> {
    let with_password: Vec<&str> = shadow
        .lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            let hash = f.next()?;
            (!hash.is_empty() && !hash.starts_with(['!', '*'])).then_some(name)
        })
        .collect();
    passwd
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 || f[0].is_empty() || f[0].starts_with('#') {
                return None;
            }
            let uid: u32 = f[2].parse().ok()?;
            let shell = f[6].trim().rsplit('/').next().unwrap_or("");
            if matches!(shell, "nologin" | "false") {
                return None;
            }
            Some((f[0].to_string(), uid, PathBuf::from(f[5]), with_password.contains(&f[0])))
        })
        .collect()
}

fn authorized_keys_files(patterns: &[String], user: &str, home: &std::path::Path) -> Vec<PathBuf> {
    const DEFAULT: [&str; 2] = [".ssh/authorized_keys", ".ssh/authorized_keys2"];
    let patterns: Vec<&str> = if patterns.is_empty() {
        DEFAULT.to_vec()
    } else {
        patterns.iter().map(String::as_str).collect()
    };
    patterns
        .into_iter()
        .filter(|p| !p.eq_ignore_ascii_case("none"))
        .map(|p| {
            let path = p
                .replace("%%", "\0")
                .replace("%h", &home.to_string_lossy())
                .replace("%u", user)
                .replace('\0', "%");
            home.join(path)
        })
        .collect()
}

fn split_key_line(line: &str) -> (Vec<&str>, &str) {
    let line = line.trim();
    if ["ssh-", "ecdsa-", "sk-"].iter().any(|t| line.starts_with(t)) {
        return (Vec::new(), line);
    }
    let mut options = Vec::new();
    let mut from = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut end = line.len();
    for (i, c) in line.char_indices() {
        match c {
            '\\' if !escaped => {
                escaped = true;
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            ',' if !quoted => {
                options.push(&line[from..i]);
                from = i + 1;
            }
            ' ' | '\t' if !quoted => {
                end = i;
                break;
            }
            _ => {}
        }
        escaped = false;
    }
    options.push(&line[from..end]);
    (options, line[end..].trim_start())
}

fn key_option<'a>(options: &[&'a str], name: &str) -> Option<&'a str> {
    options.iter().find_map(|o| {
        let (key, value) = o.split_once('=').unwrap_or((o, ""));
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim_matches('"'))
    })
}

pub(crate) fn key_type_and_comment(line: &str) -> (String, String) {
    let (_, key) = split_key_line(line);
    let (key_type, rest) = key.split_once([' ', '\t']).unwrap_or((key, ""));
    let comment = rest.trim_start().split_once([' ', '\t']).map_or("", |(_, c)| c.trim());
    (key_type.to_string(), comment.to_string())
}

fn line_opens_a_shell(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return false;
    }
    let (options, _) = split_key_line(line);
    key_option(&options, "command").is_none()
        && key_option(&options, "cert-authority").is_none()
        && key_option(&options, "expiry-time").is_none_or(still_valid)
}

fn still_valid(expiry: &str) -> bool {
    let (digits, utc) = expiry.strip_suffix(['Z', 'z']).map_or((expiry, false), |d| (d, true));
    if !matches!(digits.len(), 8 | 12 | 14) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    const FORM: &str = "%Y%m%d%H%M%S";
    let now = if utc { chrono::Utc::now().format(FORM) } else { chrono::Local::now().format(FORM) };
    format!("{digits:0<14}") > now.to_string()
}

async fn key_way(text: &str, kept_here: &HashMap<String, String>) -> Way {
    let mut best = Way::No;
    for line in text.lines().filter(|l| line_opens_a_shell(l)) {
        let Ok(fp) = fingerprint(line.trim()).await else {
            continue;
        };
        if !kept_here.contains_key(&fp) && key_option(&split_key_line(line).0, "from").is_none() {
            return Way::Yes;
        }
        best = Way::Maybe;
    }
    best
}

async fn login_key(files: &[PathBuf], kept_here: &HashMap<String, String>) -> Way {
    let mut best = Way::No;
    for file in files {
        best = best.max(match read_key_text(file).await {
            Ok(text) => key_way(&text, kept_here).await,
            Err(_) => Way::Maybe,
        });
        if best == Way::Yes {
            break;
        }
    }
    best
}

async fn login_accounts(cfg: &Effective) -> Vec<LoginAccount> {
    let by_group = !cfg.allow_groups.is_empty() || !cfg.deny_groups.is_empty();
    let mut out = Vec::new();
    for (name, uid, home, has_password) in read_login_accounts().await {
        let files = authorized_keys_files(&cfg.authorized_keys_files, &name, &home);
        let kept_here = scan_pub_files(&home.join(".ssh")).await;
        let groups: Vec<String> = match by_group {
            true => exec::run("id", ["-Gn", name.as_str()])
                .await
                .map(|o| o.stdout.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default(),
            false => Vec::new(),
        };
        out.push(LoginAccount {
            uid,
            has_password,
            key: login_key(&files, &kept_here).await,
            allowed: allowed_by_rules(cfg, &name, &groups),
            name,
        });
    }
    out
}

fn session_timeout_minutes(values: &[&str]) -> u32 {
    values
        .iter()
        .flat_map(|v| v.split_whitespace())
        .filter_map(|entry| entry.split_once('='))
        .find(|(kind, _)| *kind == "session" || *kind == "*")
        .and_then(|(_, t)| parse_sshd_time(t))
        .map(|secs| u32::try_from(secs.saturating_add(59) / 60).unwrap_or(u32::MAX))
        .unwrap_or(0)
}

fn parse_sshd_time(s: &str) -> Option<u64> {
    let mut total: u64 = 0;
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().ok()?;
        num.clear();
        let unit = match c.to_ascii_lowercase() {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 604_800,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
    }
    if !num.is_empty() {
        total = total.checked_add(num.parse().ok()?)?;
    }
    Some(total)
}

fn set_directive(body: &str, name: &str, value: Option<&str>) -> String {
    let mut out = String::with_capacity(body.len() + 64);
    let mut written = false;
    for line in body.lines() {
        let key = line.split_whitespace().next().unwrap_or("");
        if key.eq_ignore_ascii_case(name) {
            if let (Some(v), false) = (value, written) {
                out.push_str(&format!("{name} {v}\n"));
                written = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if let (Some(v), false) = (value, written) {
        out.push_str(&format!("{name} {v}\n"));
    }
    out
}

fn comment_out_directive(body: &str, name: &str) -> String {
    let mut out = String::with_capacity(body.len() + 128);
    for line in body.lines() {
        let key = line.split_whitespace().next().unwrap_or("");
        if key.eq_ignore_ascii_case(name) {
            out.push_str(&format!("#{line} # moved to {PANEL_DROPIN_PATH} by vps-panel\n"));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

struct SshdSnapshot {
    dropin: Option<String>,
    main: Option<String>,
}

async fn restore_sshd_files(snap: &SshdSnapshot) {
    let dropin = std::path::Path::new(PANEL_DROPIN_PATH);
    match &snap.dropin {
        Some(body) => {
            let _ = fs_atomic::write(dropin, body.as_bytes(), 0o644).await;
        }
        None => {
            let _ = fs_atomic::remove_if_exists(dropin).await;
        }
    }
    if let Some(body) = &snap.main {
        let _ = fs_atomic::write(std::path::Path::new(SSHD_CONFIG_PATH), body.as_bytes(), 0o644)
            .await;
    }
}

async fn listeners_on(port: u16) -> Vec<String> {
    let filter = format!("sport = :{port}");
    exec::run("ss", ["-Hltn", filter.as_str()])
        .await
        .map(|o| o.stdout.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

fn port_is_taken(port: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
    let in_use = |bound: std::io::Result<TcpListener>| {
        bound.is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
    };
    in_use(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)))
        || in_use(TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)))
}

fn families(sockets: &[String]) -> (bool, bool) {
    let local = |l: &String| l.split_whitespace().nth(3).unwrap_or("").to_string();
    let (v6, v4): (Vec<_>, Vec<_>) = sockets.iter().map(local).partition(|a| a.starts_with(['[', '*']));
    let both = v6.iter().any(|a| a.starts_with('*'));
    (both || !v4.is_empty(), !v6.is_empty())
}

async fn wait_for_listen(port: u16, wanted: (bool, bool)) -> bool {
    for _ in 0..20 {
        let sockets = listeners_on(port).await;
        let (v4, v6) = families(&sockets);
        if !sockets.is_empty() && (v4 || !wanted.0) && (v6 || !wanted.1) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    false
}

async fn apply_sshd(port_changed: bool, socket_activated: bool) -> AgentResult<()> {
    if port_changed && socket_activated {
        exec::run("systemctl", ["daemon-reload"]).await?;
        exec::run("systemctl", ["restart", "ssh.socket"]).await?;
        return Ok(());
    }
    if exec::run("systemctl", ["try-reload-or-restart", "ssh"]).await.is_err() {
        exec::run("systemctl", ["try-reload-or-restart", "sshd"]).await?;
    }
    Ok(())
}

async fn start_sshd_again(socket_activated: bool) {
    if socket_activated {
        let _ = exec::run("systemctl", ["reset-failed", "ssh.socket"]).await;
        let _ = apply_sshd(true, true).await;
        return;
    }
    for unit in ["ssh", "sshd"] {
        let _ = exec::run("systemctl", ["reset-failed", unit]).await;
        if exec::run("systemctl", ["restart", unit]).await.is_ok() {
            return;
        }
    }
}

async fn set_jail_port(port: u16) {
    let path = std::path::Path::new(SSHD_JAIL_PORT_PATH);
    if !path.parent().is_some_and(|d| d.exists()) {
        return;
    }
    let res = if port == 22 {
        fs_atomic::remove_if_exists(path).await
    } else {
        let body = format!("# Managed by vps-panel (Settings > SSH server).\n[sshd]\nport = {port}\n");
        fs_atomic::write(path, body.as_bytes(), 0o644).await
    };
    if res.is_ok() {
        let _ = exec::run("fail2ban-client", ["reload", "sshd"]).await;
    }
}

pub async fn config_set(
    Json(req): Json<SshServerConfigUpdate>,
) -> AgentResult<Json<OkResponse>> {
    if req.port.is_none()
        && req.idle_timeout_minutes.is_none()
        && req.password_auth.is_none()
        && req.permit_root_login.is_none()
    {
        return Err(AgentError::Invalid("no fields to update".into()));
    }
    if req.port == Some(0) {
        return Err(AgentError::Invalid("port must be 1..=65535".into()));
    }
    if req.idle_timeout_minutes.is_some_and(|m| m > 24 * 60) {
        return Err(AgentError::Invalid("idle timeout must be 0..=1440 minutes".into()));
    }
    if let Some(mode) = &req.permit_root_login {
        if !ROOT_LOGIN_MODES.contains(&mode.as_str()) {
            return Err(AgentError::Invalid(format!(
                "permit_root_login must be one of: {}",
                ROOT_LOGIN_MODES.join(", ")
            )));
        }
    }

    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = LOCK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;

    let before = effective_config().await?;
    if !req.force {
        let login_before = before.login_policy();
        let login_after = LoginPolicy {
            passwords: req.password_auth.unwrap_or(login_before.passwords),
            keys: login_before.keys,
            root_login: req
                .permit_root_login
                .clone()
                .unwrap_or_else(|| login_before.root_login.clone()),
        };
        if login_after != login_before {
            let accounts = login_accounts(&before).await;
            if let Some(why) = lockout_reason(&login_before, &login_after, &accounts) {
                return Err(AgentError::Conflict(why));
            }
        }
    }
    let old_port = before.ports.first().copied().unwrap_or(22);
    let new_port = req.port.filter(|p| *p != old_port);
    if let Some(p) = new_port {
        if port_is_taken(p) {
            return Err(AgentError::Conflict(format!(
                "port {p} is already in use by another service"
            )));
        }
    }

    let dropin_path = std::path::Path::new(PANEL_DROPIN_PATH);
    let old_dropin = fs::read_to_string(dropin_path).await.ok();
    let mut dropin = old_dropin
        .clone()
        .unwrap_or_else(|| DROPIN_HEADER.to_string());
    if let Some(p) = new_port {
        dropin = set_directive(&dropin, "Port", Some(&p.to_string()));
    }
    if let Some(mins) = req.idle_timeout_minutes {
        let session = (mins > 0).then(|| format!("session={mins}m"));
        dropin = set_directive(&dropin, "ChannelTimeout", session.as_deref());
        let unused = (mins > 0).then(|| format!("{mins}m"));
        dropin = set_directive(&dropin, "UnusedConnectionTimeout", unused.as_deref());
    }
    if let Some(allow) = req.password_auth {
        let v = if allow { "yes" } else { "no" };
        dropin = set_directive(&dropin, "PasswordAuthentication", Some(v));
        dropin = set_directive(&dropin, "KbdInteractiveAuthentication", Some(v));
    }
    if let Some(mode) = &req.permit_root_login {
        dropin = set_directive(&dropin, "PermitRootLogin", Some(mode));
    }

    let main_path = std::path::Path::new(SSHD_CONFIG_PATH);
    let mut snap = SshdSnapshot { dropin: old_dropin, main: None };
    let mut new_main = None;
    if new_port.is_some() {
        let current = fs::read_to_string(main_path).await.map_err(AgentError::Io)?;
        let commented = comment_out_directive(&current, "Port");
        if commented != current {
            snap.main = Some(current);
            new_main = Some(commented);
        }
    }

    fs_atomic::ensure_dir(dropin_path.parent().unwrap(), 0o755).await?;
    fs_atomic::write(dropin_path, dropin.as_bytes(), 0o644).await?;
    if let Some(body) = &new_main {
        if let Err(e) = fs_atomic::write(main_path, body.as_bytes(), 0o644).await {
            restore_sshd_files(&snap).await;
            return Err(e);
        }
    }

    if let Err(e) = exec::run("sshd", ["-t"]).await {
        restore_sshd_files(&snap).await;
        return Err(AgentError::Invalid(format!(
            "sshd rejected the new settings, nothing was changed: {e}"
        )));
    }

    let after = match effective_config().await {
        Ok(a) => a,
        Err(e) => {
            restore_sshd_files(&snap).await;
            return Err(e);
        }
    };
    let mut ignored = Vec::new();
    if let Some(p) = new_port {
        if after.ports != [p] {
            ignored.push(format!("Port {p} (sshd would listen on {:?})", after.ports));
        }
    }
    if let Some(m) = req.idle_timeout_minutes {
        if after.idle_timeout_minutes != m {
            ignored.push(format!("idle timeout {m} min"));
        }
    }
    if let Some(a) = req.password_auth {
        if after.password_auth != a || after.kbd_interactive != a {
            ignored.push(format!("PasswordAuthentication {}", if a { "yes" } else { "no" }));
        }
    }
    if let Some(mode) = &req.permit_root_login {
        if &after.permit_root_login != mode {
            ignored.push(format!("PermitRootLogin {mode}"));
        }
    }
    if !ignored.is_empty() {
        restore_sshd_files(&snap).await;
        return Err(AgentError::Invalid(format!(
            "sshd would not use: {}. Another sshd config file overrides {PANEL_DROPIN_PATH}; \
             check that {SSHD_CONFIG_PATH} starts with `Include /etc/ssh/sshd_config.d/*.conf`. \
             Nothing was changed.",
            ignored.join("; ")
        )));
    }

    let socket_activated = exec::run("systemctl", ["is-active", "--quiet", "ssh.socket"])
        .await
        .is_ok();

    let Some(p) = new_port else {
        if let Err(e) = apply_sshd(false, socket_activated).await {
            restore_sshd_files(&snap).await;
            return Err(AgentError::Invalid(format!(
                "sshd did not reload, the previous settings were restored: {e}"
            )));
        }
        return Ok(Json(OkResponse::default()));
    };

    let listened = families(&listeners_on(old_port).await);
    let firewall = match SshPortRules::open_new(old_port, p).await {
        Ok(rules) => rules,
        Err(e) => {
            restore_sshd_files(&snap).await;
            return Err(e);
        }
    };
    let applied = apply_sshd(true, socket_activated).await;
    if applied.is_err() || !wait_for_listen(p, listened).await {
        restore_sshd_files(&snap).await;
        start_sshd_again(socket_activated).await;
        firewall.close_new().await;
        let now = if wait_for_listen(old_port, (false, false)).await {
            format!("the previous settings were restored and port {old_port} stays open")
        } else {
            format!(
                "the previous settings were restored, but SSH does not answer on port {old_port} either. \
                 Start it from the panel terminal with: systemctl restart ssh"
            )
        };
        return Err(AgentError::Invalid(format!(
            "sshd did not start listening on port {p}{}; {now}",
            applied.err().map(|e| format!(" ({e})")).unwrap_or_default()
        )));
    }
    firewall.close_old().await;
    set_jail_port(p).await;

    Ok(Json(OkResponse::default()))
}

#[derive(Deserialize)]
pub struct UserQuery {
    pub user: String,
}

#[derive(Deserialize)]
pub struct AddKey {
    pub user: String,
    pub key: String,
    pub label: Option<String>,
}

#[derive(Serialize)]
pub struct KeyRow {
    pub fingerprint: String,
    pub key_type: String,
    pub comment: String,
    pub keypair_name: Option<String>,
    pub authorized: bool,
    pub opens_shell: bool,
}

pub async fn list(Query(q): Query<UserQuery>) -> AgentResult<Json<Vec<KeyRow>>> {
    let path = authorized_keys_path(&q.user)?;
    let ssh_dir = ssh_home_dir_lookup(&q.user)?;
    Ok(Json(list_rows(&path, &ssh_dir).await?))
}

async fn list_rows(
    authorized_keys: &std::path::Path,
    ssh_dir: &std::path::Path,
) -> AgentResult<Vec<KeyRow>> {
    let body = read_key_text(authorized_keys).await?;
    let pub_index = scan_pub_files(ssh_dir).await;
    let mut rows = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key_type, comment) = key_type_and_comment(trimmed);
        match fingerprint(trimmed).await {
            Ok(fp) => {
                let keypair_name = pub_index.get(&fp).cloned();
                rows.push(KeyRow {
                    fingerprint: fp,
                    key_type,
                    comment,
                    keypair_name,
                    authorized: true,
                    opens_shell: line_opens_a_shell(trimmed),
                })
            }
            Err(_) => rows.push(KeyRow {
                fingerprint: format!("line-{}", i + 1),
                key_type: "unknown".into(),
                comment: format!("line {} is not a key", i + 1),
                keypair_name: None,
                authorized: true,
                opens_shell: false,
            }),
        }
    }

    let mut not_login: Vec<(&String, &String)> = pub_index
        .iter()
        .filter(|(fp, name)| {
            is_keypair_name(name) && !rows.iter().any(|r| &r.fingerprint == *fp)
        })
        .collect();
    not_login.sort_by(|a, b| a.1.cmp(b.1));
    for (fp, name) in not_login {
        let content = read_key_text(&ssh_dir.join(format!("{name}.pub"))).await.unwrap_or_default();
        let (key_type, comment) = key_type_and_comment(&content);
        rows.push(KeyRow {
            fingerprint: fp.clone(),
            key_type,
            comment,
            keypair_name: Some(name.clone()),
            authorized: false,
            opens_shell: false,
        });
    }
    Ok(rows)
}

async fn scan_pub_files(
    ssh_dir: &std::path::Path,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(mut rd) = fs::read_dir(ssh_dir).await else {
        return out;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let file_name = entry.file_name();
        let s = file_name.to_string_lossy();
        let Some(base) = s.strip_suffix(".pub") else {
            continue;
        };
        if fs::symlink_metadata(ssh_dir.join(base)).await.is_err() {
            continue;
        }
        let Ok(content) = read_user_file(&entry.path()).await else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(fp) = fingerprint(trimmed).await {
            out.insert(fp, base.to_string());
        }
    }
    out
}

#[derive(Serialize)]
pub struct KeyContent {
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
}

impl KeyContent {
    fn text(content: String) -> Json<KeyContent> {
        Json(KeyContent { content, seen: None })
    }

    fn file(content: String) -> Json<KeyContent> {
        Json(KeyContent { seen: Some(mark_of(&content)), content })
    }
}

fn mark_of(content: &str) -> String {
    Sha256::digest(content.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

async fn refuse_changed_file(body: &UpdateKeyBody, path: &std::path::Path) -> AgentResult<()> {
    let Some(seen) = body.seen.as_ref() else {
        return Ok(());
    };
    if *seen == mark_of(&read_user_file(path).await?) {
        return Ok(());
    }
    Err(AgentError::Conflict(
        "this file was changed after you opened it. Close it, open it again and repeat your change.".into(),
    ))
}

pub async fn get_public_key(
    Path(fp): Path<String>,
    Query(q): Query<UserQuery>,
) -> AgentResult<Json<KeyContent>> {
    let path = authorized_keys_path(&q.user)?;
    let ssh_dir = ssh_home_dir_lookup(&q.user)?;
    public_key_line(&path, &ssh_dir, &fp)
        .await?
        .map(KeyContent::text)
        .ok_or(AgentError::NotFound)
}

async fn public_key_line(
    authorized_keys: &std::path::Path,
    ssh_dir: &std::path::Path,
    fp: &str,
) -> AgentResult<Option<String>> {
    let body = read_key_text(authorized_keys).await?;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Ok(line_fp) = fingerprint(trimmed).await {
            if line_fp == fp {
                return Ok(Some(trimmed.to_string()));
            }
        }
    }
    let Some(name) = scan_pub_files(ssh_dir).await.remove(fp) else {
        return Ok(None);
    };
    let content = read_user_file(&ssh_dir.join(format!("{name}.pub"))).await?;
    Ok(Some(content.trim().to_string()))
}

#[derive(Deserialize)]
pub struct PrivateKeyQuery {
    pub user: String,
    pub name: String,
}

pub async fn get_private_key(
    Query(q): Query<PrivateKeyQuery>,
) -> AgentResult<Json<KeyContent>> {
    if !is_keypair_name(&q.name) {
        return Err(AgentError::Invalid("invalid keypair name".into()));
    }
    let ssh_dir = ssh_home_dir_lookup(&q.user)?;
    let content = read_text(&ssh_dir.join(&q.name)).await?.ok_or(AgentError::NotFound)?;
    Ok(KeyContent::text(content))
}

#[derive(Deserialize)]
pub struct UpdateKeyBody {
    pub content: String,
    #[serde(default)]
    pub seen: Option<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Serialize)]
pub struct UpdateKeyResp {
    pub ok: bool,
    pub fingerprint: Option<String>,
}

pub async fn update_public_key(
    Path(fp): Path<String>,
    Query(q): Query<UserQuery>,
    Json(body): Json<UpdateKeyBody>,
) -> AgentResult<Json<UpdateKeyResp>> {
    let new_line = body.content.trim().to_string();
    if new_line.split_whitespace().count() < 2 {
        return Err(AgentError::Invalid(
            "public key must be at least: <type> <base64>".into(),
        ));
    }
    if new_line.contains(['\n', '\r']) {
        return Err(AgentError::Invalid("public key must be a single line".into()));
    }
    let new_fp = fingerprint(&new_line)
        .await
        .map_err(|_| AgentError::Invalid("not a valid SSH public key".into()))?;
    let ssh_dir = ssh_home_dir_lookup(&q.user)?;
    let path = authorized_keys_path(&q.user)?;
    refuse_unread_key_file(&q.user, &path).await?;
    let _guard = lock_key_files().await;
    let existing = read_user_file(&path).await?;
    if new_fp != fp && has_key_with_fingerprint(&existing, &new_fp).await {
        return Err(AgentError::Conflict(format!(
            "this key is already authorised for {}",
            q.user
        )));
    }
    let mut out_lines: Vec<String> = Vec::with_capacity(existing.lines().count() + 1);
    let mut replaced = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out_lines.push(line.to_string());
            continue;
        }
        if !replaced {
            if let Ok(line_fp) = fingerprint(trimmed).await {
                if line_fp == fp {
                    out_lines.push(new_line.clone());
                    replaced = true;
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
    }
    if !replaced {
        return Err(AgentError::NotFound);
    }
    let mut body_out = out_lines.join("\n");
    if !body_out.ends_with('\n') {
        body_out.push('\n');
    }
    if !body.force {
        if let Some(why) = key_lockout_reason(&q.user, &path, &body_out).await {
            return Err(AgentError::Conflict(why));
        }
    }
    fs_atomic::ensure_dir(path.parent().unwrap(), 0o700).await?;
    fs_atomic::write(&path, body_out.as_bytes(), 0o600).await?;
    chown_for_user(&q.user, &path)?;

    let pub_index = scan_pub_files(&ssh_dir).await;
    if let Some(name) = pub_index.get(&fp).filter(|_| new_fp == fp) {
        let pub_path = ssh_dir.join(format!("{name}.pub"));
        let content = format!("{}\n", split_key_line(&new_line).1);
        if let Err(e) = fs_atomic::write(&pub_path, content.as_bytes(), 0o644).await {
            tracing::warn!(
                target: "ssh.update_public_key",
                error = %e,
                path = %pub_path.display(),
                "synced authorized_keys but failed to rewrite matching .pub file"
            );
        } else {
            let _ = chown_for_user(&q.user, &pub_path);
        }
    }

    Ok(Json(UpdateKeyResp {
        ok: true,
        fingerprint: Some(new_fp),
    }))
}

#[derive(Deserialize)]
pub struct SshFileQuery {
    pub user: String,
}

fn ssh_config_path(user: &str) -> AgentResult<PathBuf> {
    Ok(ssh_home_dir_lookup(user)?.join("config"))
}

pub async fn get_authorized_keys_file(
    Query(q): Query<SshFileQuery>,
) -> AgentResult<Json<KeyContent>> {
    let path = authorized_keys_path(&q.user)?;
    let content = read_user_file(&path).await?;
    Ok(KeyContent::file(content))
}

pub async fn put_authorized_keys_file(
    Query(q): Query<SshFileQuery>,
    Json(body): Json<UpdateKeyBody>,
) -> AgentResult<Json<UpdateKeyResp>> {
    let path = authorized_keys_path(&q.user)?;
    let _guard = lock_key_files().await;
    refuse_changed_file(&body, &path).await?;
    let mut content = body.content;
    if !content.ends_with('\n') {
        content.push('\n');
    }
    if !body.force {
        if let Some(why) = key_lockout_reason(&q.user, &path, &content).await {
            return Err(AgentError::Conflict(why));
        }
    }
    fs_atomic::ensure_dir(path.parent().unwrap(), 0o700).await?;
    fs_atomic::write(&path, content.as_bytes(), 0o600).await?;
    chown_for_user(&q.user, &path)?;
    Ok(Json(UpdateKeyResp { ok: true, fingerprint: None }))
}

pub async fn get_ssh_config_file(
    Query(q): Query<SshFileQuery>,
) -> AgentResult<Json<KeyContent>> {
    let path = ssh_config_path(&q.user)?;
    let content = read_user_file(&path).await?;
    Ok(KeyContent::file(content))
}

pub async fn put_ssh_config_file(
    Query(q): Query<SshFileQuery>,
    Json(body): Json<UpdateKeyBody>,
) -> AgentResult<Json<UpdateKeyResp>> {
    let path = ssh_config_path(&q.user)?;
    let _guard = lock_key_files().await;
    refuse_changed_file(&body, &path).await?;
    let mut content = body.content;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    fs_atomic::ensure_dir(path.parent().unwrap(), 0o700).await?;
    fs_atomic::write(&path, content.as_bytes(), 0o600).await?;
    chown_for_user(&q.user, &path)?;
    Ok(Json(UpdateKeyResp { ok: true, fingerprint: None }))
}

pub async fn update_private_key(
    Query(q): Query<PrivateKeyQuery>,
    Json(body): Json<UpdateKeyBody>,
) -> AgentResult<Json<UpdateKeyResp>> {
    if !is_keypair_name(&q.name) {
        return Err(AgentError::Invalid("invalid keypair name".into()));
    }
    let trimmed = body.content.trim();
    if !trimmed.starts_with("-----BEGIN") {
        return Err(AgentError::Invalid(
            "private key must be a PEM/OpenSSH block starting with -----BEGIN".into(),
        ));
    }
    let ssh_dir = ssh_home_dir_lookup(&q.user)?;
    fs_atomic::ensure_dir(&ssh_dir, 0o700).await?;
    let priv_path = ssh_dir.join(&q.name);
    let mut to_write = trimmed.to_string();
    if !to_write.ends_with('\n') {
        to_write.push('\n');
    }
    let _guard = lock_key_files().await;
    fs_atomic::write(&priv_path, to_write.as_bytes(), 0o600).await?;
    chown_for_user(&q.user, &priv_path)?;
    let pub_path = ssh_dir.join(format!("{}.pub", q.name));
    let old_pub = read_user_file(&pub_path).await.unwrap_or_default();
    if let Some(line) = matching_public_key(&to_write, &old_pub).await {
        fs_atomic::write(&pub_path, format!("{line}\n").as_bytes(), 0o644).await?;
        chown_for_user(&q.user, &pub_path)?;
    }
    Ok(Json(UpdateKeyResp {
        ok: true,
        fingerprint: None,
    }))
}

async fn matching_public_key(private_key: &str, old_public: &str) -> Option<String> {
    let dir = tempfile::tempdir().ok()?;
    let file = dir.path().join("key");
    fs_atomic::write(&file, private_key.as_bytes(), 0o600).await.ok()?;
    let out = exec::run("ssh-keygen", ["-y", "-P", "", "-f", file.to_str()?]).await.ok()?;
    let line = out.stdout.trim().to_string();
    let new_fp = fingerprint(&line).await.ok()?;
    if fingerprint(old_public.trim()).await.is_ok_and(|fp| fp == new_fp) {
        return None;
    }
    let (_, old_comment) = key_type_and_comment(old_public);
    let (_, comment) = key_type_and_comment(&line);
    Some(if comment.is_empty() { format!("{line} {old_comment}").trim().to_string() } else { line })
}

fn authorized_line(key: &str, label: &str) -> AgentResult<String> {
    let key = key.trim();
    if key.split_whitespace().count() < 2 {
        return Err(AgentError::Invalid(
            "key must be at least: <type> <base64>".into(),
        ));
    }
    if key.contains(['\n', '\r']) || label.contains(['\n', '\r']) {
        return Err(AgentError::Invalid(
            "the key and its label must each be a single line".into(),
        ));
    }
    Ok(if label.is_empty() {
        key.to_string()
    } else {
        format!("{key} {label}")
    })
}

pub async fn add(Json(req): Json<AddKey>) -> AgentResult<Json<OkResponse>> {
    let path = authorized_keys_path(&req.user)?;
    let line = authorized_line(&req.key, req.label.as_deref().unwrap_or(""))?;
    let fp = fingerprint(&line)
        .await
        .map_err(|_| AgentError::Invalid("not a valid SSH public key".into()))?;
    refuse_unread_key_file(&req.user, &path).await?;
    let _guard = lock_key_files().await;
    let mut content = read_user_file(&path).await?;
    if has_key_with_fingerprint(&content, &fp).await {
        return Err(AgentError::Conflict(format!(
            "this key is already authorised for {}",
            req.user
        )));
    }
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&line);
    content.push('\n');
    fs_atomic::ensure_dir(path.parent().unwrap(), 0o700).await?;
    fs_atomic::write(&path, content.as_bytes(), 0o600).await?;
    chown_for_user(&req.user, &path)?;
    Ok(Json(OkResponse::default()))
}

async fn refuse_unread_key_file(user: &str, path: &std::path::Path) -> AgentResult<()> {
    let (Ok(cfg), Some(home)) = (effective_config().await, path.parent().and_then(|d| d.parent())) else {
        return Ok(());
    };
    let files = authorized_keys_files(&cfg.authorized_keys_files, user, home);
    if files.iter().any(|f| f == path) {
        return Ok(());
    }
    let files: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    Err(AgentError::Invalid(if files.is_empty() {
        "the SSH server on this machine does not use key files (AuthorizedKeysFile none), so a key saved \
         here would not log in. Nothing was changed."
            .into()
    } else {
        format!(
            "the SSH server on this machine reads the keys of {user} from {}, not from {}, so a key saved \
             here would not log in. Nothing was changed. Add the key to that file instead.",
            files.join(" and "),
            path.display()
        )
    }))
}

pub(crate) async fn has_key_with_fingerprint(body: &str, fp: &str) -> bool {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if fingerprint(trimmed).await.is_ok_and(|line_fp| line_fp == fp) {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
pub struct GenerateKeypair {
    pub user: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct GenerateKeypairResp {
    pub ok: bool,
    pub public_key: String,
    pub private_key_path: String,
    pub public_key_path: String,
}

const KEYPAIR_NAME_RE: &str = r"^[a-z0-9][a-z0-9_-]{0,30}[a-z0-9]$";

pub async fn generate_keypair(
    Json(req): Json<GenerateKeypair>,
) -> AgentResult<Json<GenerateKeypairResp>> {
    if !is_safe_user(&req.user) {
        return Err(AgentError::Invalid("invalid user".into()));
    }
    if !regex::Regex::new(KEYPAIR_NAME_RE)
        .unwrap()
        .is_match(&req.name)
    {
        return Err(AgentError::Invalid(
            "keypair name must be lowercase alphanumeric (with `_` or `-`), 2-32 chars".into(),
        ));
    }
    if !is_keypair_name(&req.name) {
        return Err(AgentError::Invalid(format!(
            "{} is a file ~/.ssh already uses; pick another keypair name",
            req.name
        )));
    }
    let ssh_dir = ssh_home_dir_lookup(&req.user)?;
    let priv_path = ssh_dir.join(&req.name);
    let pub_path = ssh_dir.join(format!("{}.pub", req.name));
    let authorized_keys = ssh_dir.join("authorized_keys");
    let config_path = ssh_dir.join("config");

    let _guard = lock_key_files().await;
    if fs::symlink_metadata(&priv_path).await.is_ok() || fs::symlink_metadata(&pub_path).await.is_ok() {
        return Err(AgentError::Conflict(format!(
            "keypair {} already exists at {}",
            req.name,
            priv_path.display()
        )));
    }

    fs_atomic::ensure_dir(&ssh_dir, 0o700).await?;
    chown_for_user_dir(&req.user, &ssh_dir)?;

    let key_comment = format!("{}@{}", req.name, req.user);
    let made = tempfile::tempdir().map_err(AgentError::Io)?;
    let made_key = made.path().join("key");
    exec::run(
        "ssh-keygen",
        [
            "-t",
            "ed25519",
            "-f",
            made_key.to_str().unwrap(),
            "-N",
            "",
            "-C",
            key_comment.as_str(),
            "-q",
        ],
    )
    .await?;
    let priv_content = fs::read(&made_key).await.map_err(AgentError::Io)?;
    let pub_content = fs::read_to_string(made.path().join("key.pub")).await.map_err(AgentError::Io)?;

    fs_atomic::write(&priv_path, &priv_content, 0o600).await?;
    fs_atomic::write(&pub_path, pub_content.as_bytes(), 0o644).await?;
    chown_for_user(&req.user, &priv_path)?;
    chown_for_user(&req.user, &pub_path)?;

    append_unique_line(&authorized_keys, pub_content.trim()).await?;
    fs_atomic::chmod(&authorized_keys, 0o600).await?;
    chown_for_user(&req.user, &authorized_keys)?;

    let host_block = format!(
        "\nHost {name}\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/{name}\n  IdentitiesOnly yes\n",
        name = req.name
    );
    append_unique_host_block(&config_path, &req.name, &host_block).await?;
    fs_atomic::chmod(&config_path, 0o600).await?;
    chown_for_user(&req.user, &config_path)?;

    Ok(Json(GenerateKeypairResp {
        ok: true,
        public_key: pub_content,
        private_key_path: priv_path.display().to_string(),
        public_key_path: pub_path.display().to_string(),
    }))
}

#[cfg(unix)]
fn chown_for_user_dir(user: &str, path: &std::path::Path) -> AgentResult<()> {
    use nix::unistd::User;
    let u = User::from_name(user)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwnam: {e}")))?
        .ok_or_else(|| AgentError::Invalid(format!("no such user: {user}")))?;
    fs_atomic::chown_blocking(path, u.uid.as_raw(), u.gid.as_raw())
}

#[cfg(not(unix))]
fn chown_for_user_dir(_user: &str, _path: &std::path::Path) -> AgentResult<()> {
    Ok(())
}

async fn append_unique_line(path: &std::path::Path, line: &str) -> AgentResult<()> {
    let mut existing = read_user_file(path).await?;
    if existing.lines().any(|l| l.trim() == line.trim()) {
        return Ok(());
    }
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(line);
    existing.push('\n');
    fs_atomic::write(path, existing.as_bytes(), 0o600).await
}

async fn append_unique_host_block(
    path: &std::path::Path,
    alias: &str,
    block: &str,
) -> AgentResult<()> {
    let existing = read_user_file(path).await?;
    let needle = format!("Host {alias}");
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed == needle
            || trimmed.starts_with(&format!("{needle} "))
            || trimmed.starts_with(&format!("{needle}\t"))
        {
            return Ok(());
        }
    }
    let mut new_content = existing;
    if !new_content.is_empty() && !new_content.ends_with('\n') {
        new_content.push('\n');
    }
    new_content.push_str(block);
    fs_atomic::write(path, new_content.as_bytes(), 0o600).await
}

fn strip_host_block(body: &str, alias: &str) -> (String, bool) {
    let mut out: Vec<&str> = Vec::new();
    let mut removed = false;
    let mut skipping = false;
    for line in body.lines() {
        let mut tokens = line.split_whitespace();
        let first = tokens.next().unwrap_or("");
        let is_host = first.eq_ignore_ascii_case("host");
        if is_host || first.eq_ignore_ascii_case("match") {
            let rest: Vec<&str> = tokens.collect();
            if is_host && rest.len() == 1 && rest[0] == alias {
                if out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
                skipping = true;
                removed = true;
                continue;
            }
            skipping = false;
        }
        if !skipping {
            out.push(line);
        }
    }
    let mut new_body = out.join("\n");
    if new_body.trim().is_empty() {
        new_body = String::new();
    } else if !new_body.ends_with('\n') {
        new_body.push('\n');
    }
    (new_body, removed)
}

#[derive(Deserialize)]
pub struct RemoveKeyQuery {
    pub user: String,
    pub purge_keypair: Option<String>,
    #[serde(default)]
    pub force: bool,
}

pub async fn remove(
    Path(fp): Path<String>,
    Query(q): Query<RemoveKeyQuery>,
) -> AgentResult<Json<OkResponse>> {
    let purge = match &q.purge_keypair {
        None => None,
        Some(name) => {
            if !is_keypair_name(name) {
                return Err(AgentError::Invalid("invalid keypair name".into()));
            }
            let ssh_dir = ssh_home_dir_lookup(&q.user)?;
            let pub_path = ssh_dir.join(format!("{name}.pub"));
            if let Some(content) = read_text(&pub_path).await? {
                let on_disk_fp = fingerprint(content.trim()).await.map_err(|_| {
                    AgentError::Invalid(format!("{name}.pub is not a valid public key"))
                })?;
                if on_disk_fp != fp {
                    return Err(AgentError::Invalid(format!(
                        "keypair '{name}' does not match this key's fingerprint; nothing was deleted"
                    )));
                }
            }
            Some((ssh_dir, name.clone()))
        }
    };

    let path = authorized_keys_path(&q.user)?;
    let _guard = lock_key_files().await;
    let (new_body, removed) = without_line(&read_user_file(&path).await?, &fp).await;
    if removed && !q.force {
        if let Some(why) = key_lockout_reason(&q.user, &path, &new_body).await {
            return Err(AgentError::Conflict(why));
        }
    }
    if removed {
        fs_atomic::write(&path, new_body.as_bytes(), 0o600).await?;
        chown_for_user(&q.user, &path)?;
    }

    if let Some((ssh_dir, name)) = purge {
        fs_atomic::remove_if_exists(&ssh_dir.join(&name)).await?;
        fs_atomic::remove_if_exists(&ssh_dir.join(format!("{name}.pub"))).await?;
        let config_path = ssh_dir.join("config");
        let existing = read_user_file(&config_path).await?;
        let (stripped, changed) = strip_host_block(&existing, &name);
        if changed {
            fs_atomic::write(&config_path, stripped.as_bytes(), 0o600).await?;
            chown_for_user(&q.user, &config_path)?;
        }
    }

    Ok(Json(OkResponse::default()))
}

pub(crate) async fn drop_authorized_line(path: &std::path::Path, fp: &str) -> AgentResult<bool> {
    let _guard = lock_key_files().await;
    let body = read_user_file(path).await?;
    let (new_body, removed) = without_line(&body, fp).await;
    if removed {
        fs_atomic::write(path, new_body.as_bytes(), 0o600).await?;
    }
    Ok(removed)
}

async fn without_line(body: &str, fp: &str) -> (String, bool) {
    let mut keep = Vec::new();
    let mut removed = false;
    for (i, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            keep.push(line.to_string());
            continue;
        }
        let this_line = match fingerprint(trimmed).await {
            Ok(this_fp) => this_fp == fp,
            Err(_) => fp == format!("line-{}", i + 1),
        };
        if this_line {
            removed = true;
        } else {
            keep.push(line.to_string());
        }
    }
    let mut new_body = keep.join("\n");
    if !new_body.ends_with('\n') {
        new_body.push('\n');
    }
    (new_body, removed)
}

pub(crate) fn authorized_keys_path(user: &str) -> AgentResult<PathBuf> {
    Ok(ssh_home_dir_lookup(user)?.join("authorized_keys"))
}

fn ssh_home_dir_lookup(user: &str) -> AgentResult<PathBuf> {
    if !is_safe_user(user) {
        return Err(AgentError::Invalid("invalid user".into()));
    }
    #[cfg(unix)]
    {
        use nix::unistd::User;
        let u = User::from_name(user)
            .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwnam: {e}")))?
            .ok_or_else(|| AgentError::Invalid(format!("no such user: {user}")))?;
        Ok(u.dir.join(".ssh"))
    }
    #[cfg(not(unix))]
    {
        if user == "root" {
            Ok(PathBuf::from("/root/.ssh"))
        } else {
            Ok(PathBuf::from(format!("/home/{user}/.ssh")))
        }
    }
}

pub(crate) async fn read_user_file(path: &std::path::Path) -> AgentResult<String> {
    Ok(read_text(path).await?.unwrap_or_default())
}

async fn read_text(path: &std::path::Path) -> AgentResult<Option<String>> {
    let body = fs_atomic::read_user_file(path).await.map_err(|e| unreadable(path, e))?;
    body.map(String::from_utf8)
        .transpose()
        .map_err(|_| AgentError::Invalid(format!("could not read {}: it is not plain text", path.display())))
}

async fn read_key_text(path: &std::path::Path) -> AgentResult<String> {
    let body = fs_atomic::read_user_file(path).await.map_err(|e| unreadable(path, e))?;
    Ok(String::from_utf8_lossy(&body.unwrap_or_default()).into_owned())
}

fn unreadable(path: &std::path::Path, e: AgentError) -> AgentError {
    match e {
        AgentError::Io(e) => AgentError::Invalid(format!("could not read {}: {e}", path.display())),
        other => other,
    }
}

fn is_keypair_name(name: &str) -> bool {
    regex::Regex::new(KEYPAIR_NAME_RE).unwrap().is_match(name)
        && !matches!(
            name,
            "authorized_keys" | "authorized_keys2" | "config" | "known_hosts" | "environment" | "rc"
        )
}

fn is_safe_user(user: &str) -> bool {
    let re = regex::Regex::new(r"^[a-z_][a-z0-9_-]{0,31}$").unwrap();
    re.is_match(user)
}

#[cfg(unix)]
pub(crate) fn chown_for_user(user: &str, path: &std::path::Path) -> AgentResult<()> {
    use nix::unistd::User;
    let u = User::from_name(user)
        .map_err(|e| AgentError::Other(anyhow::anyhow!("getpwnam: {e}")))?
        .ok_or_else(|| AgentError::Invalid(format!("no such user: {user}")))?;
    let parent = path.parent().unwrap();
    let _ = fs_atomic::chown_blocking(parent, u.uid.as_raw(), u.gid.as_raw());
    fs_atomic::chown_blocking(path, u.uid.as_raw(), u.gid.as_raw())
}

#[cfg(not(unix))]
pub(crate) fn chown_for_user(_user: &str, _path: &std::path::Path) -> AgentResult<()> {
    Ok(())
}

pub(crate) async fn fingerprint(key_line: &str) -> AgentResult<String> {
    let out = exec::run_with_input("ssh-keygen", ["-lf", "/dev/stdin"], key_line).await?;
    let parts: Vec<&str> = out.stdout.split_whitespace().collect();
    let fp = parts.get(1).copied().unwrap_or("").to_string();
    Ok(fp)
}

#[cfg(test)]
mod tests {
    use super::strip_host_block;

    use super::{
        comment_out_directive, parse_effective, parse_sshd_time, session_timeout_minutes,
        set_directive,
    };

    const DUMP: &str = "port 2222\nport 22\npermitrootlogin without-password\n\
                        passwordauthentication no\nkbdinteractiveauthentication no\n\
                        channeltimeout session=30m\n";

    #[test]
    fn effective_config_from_sshd_dump() {
        let e = parse_effective(DUMP);
        assert_eq!(e.ports, vec![2222, 22]);
        assert_eq!(e.permit_root_login, "prohibit-password");
        assert!(!e.password_auth);
        assert!(!e.kbd_interactive);
        assert_eq!(e.idle_timeout_minutes, 30);
    }

    #[test]
    fn socket_ports_from_systemctl_show() {
        assert_eq!(super::parse_socket_ports("Listen=[::]:2222 (Stream)\n"), vec![2222]);
        assert_eq!(
            super::parse_socket_ports(
                "Listen=0.0.0.0:22 (Stream)\nListen=[::]:22 (Stream)\nListen=/run/x.sock (Stream)\n"
            ),
            vec![22]
        );
        assert!(super::parse_socket_ports("Listen=\n").is_empty());
    }

    use super::{lockout_reason, Way};

    fn policy(passwords: bool, root_login: &str) -> super::LoginPolicy {
        super::LoginPolicy { passwords, keys: true, root_login: root_login.to_string() }
    }

    fn account(uid: u32, has_password: bool, has_key: bool) -> super::LoginAccount {
        super::LoginAccount {
            name: format!("user{uid}"),
            uid,
            has_password,
            key: if has_key { Way::Yes } else { Way::No },
            allowed: Way::Yes,
        }
    }

    #[test]
    fn a_change_that_takes_the_last_way_in_is_refused() {
        let open = policy(true, "yes");
        let root_pw = [account(0, true, false)];
        let why = lockout_reason(&open, &policy(false, "yes"), &root_pw).unwrap();
        assert!(why.contains("password login would be off"), "{why}");
        let why = lockout_reason(&open, &policy(true, "prohibit-password"), &root_pw).unwrap();
        assert!(why.contains("root would need a key"), "{why}");
        let why = lockout_reason(&open, &policy(true, "no"), &root_pw).unwrap();
        assert!(why.contains("root could no longer log in"), "{why}");

        let root_key = [account(0, true, true)];
        assert!(lockout_reason(&open, &policy(false, "prohibit-password"), &root_key).is_none());
        assert!(lockout_reason(&open, &policy(false, "no"), &root_key).is_some());
        assert!(lockout_reason(&open, &policy(false, "forced-commands-only"), &root_key).is_some());

        let with_user = [account(0, true, false), account(1000, true, false)];
        assert!(lockout_reason(&open, &policy(true, "prohibit-password"), &with_user).is_none());
        assert!(lockout_reason(&open, &policy(false, "yes"), &with_user).is_some());
        let user_key = [account(0, true, false), account(1000, false, true)];
        assert!(lockout_reason(&open, &policy(false, "no"), &user_key).is_none());
        let with_service = [account(0, true, false), account(114, false, false)];
        assert!(lockout_reason(&open, &policy(true, "no"), &with_service).is_some());
    }

    #[test]
    fn a_change_that_takes_no_way_in_is_not_refused() {
        let root_pw = [account(0, true, false)];
        assert!(lockout_reason(&policy(true, "yes"), &policy(true, "yes"), &root_pw).is_none());
        let closed = policy(false, "prohibit-password");
        assert!(lockout_reason(&closed, &policy(true, "yes"), &root_pw).is_none());
        assert!(lockout_reason(&closed, &policy(false, "no"), &root_pw).is_none());
        assert!(lockout_reason(&policy(true, "yes"), &policy(false, "no"), &[]).is_none());
    }

    #[test]
    fn login_accounts_from_passwd_and_shadow() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\n\
                      daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
                      postgres:x:114:120:PostgreSQL:/var/lib/postgresql:/bin/bash\n\
                      apps:x:998:998::/srv/apps:/bin/bash\n\
                      adrian:x:1000:1000:,,,:/home/adrian:/bin/zsh\n\
                      ghost:x:1001:1001::/home/ghost:/bin/false\n\
                      broken line\n";
        let shadow = "root:$y$j9T$salt$hash:19000:0:99999:7:::\n\
                      daemon:*:19000:0:99999:7:::\n\
                      postgres:!:19000::::::\n\
                      apps:!*:19000::::::\n\
                      adrian:$6$salt$hash:19000:0:99999:7:::\n\
                      ghost:$6$salt$hash:19000:0:99999:7:::\n";
        let accounts = super::parse_login_accounts(passwd, shadow);
        let summary: Vec<(&str, u32, &str, bool)> = accounts
            .iter()
            .map(|(n, uid, home, pw)| (n.as_str(), *uid, home.to_str().unwrap(), *pw))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("root", 0, "/root", true),
                ("postgres", 114, "/var/lib/postgresql", false),
                ("apps", 998, "/srv/apps", false),
                ("adrian", 1000, "/home/adrian", true),
            ]
        );
        assert!(super::parse_login_accounts(passwd, "").iter().all(|a| !a.3));
    }

    #[test]
    fn authorized_keys_files_follow_the_sshd_setting() {
        let home = std::path::Path::new("/home/adrian");
        let files = |patterns: &[&str]| {
            let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
            super::authorized_keys_files(&patterns, "adrian", home)
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            files(&[]),
            vec!["/home/adrian/.ssh/authorized_keys", "/home/adrian/.ssh/authorized_keys2"]
        );
        assert_eq!(
            files(&["%h/.ssh/keys", "/etc/ssh/keys/%u", "%%u"]),
            vec!["/home/adrian/.ssh/keys", "/etc/ssh/keys/adrian", "/home/adrian/%u"]
        );
        assert!(files(&["none"]).is_empty());
        let e = parse_effective("authorizedkeysfile .ssh/authorized_keys .ssh/authorized_keys2\n");
        assert_eq!(e.authorized_keys_files, vec![".ssh/authorized_keys", ".ssh/authorized_keys2"]);
    }

    #[test]
    fn a_key_with_a_forced_command_does_not_open_a_shell() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGh laptop";
        assert!(super::line_opens_a_shell(key));
        assert!(super::line_opens_a_shell(&format!("from=\"10.0.0.0/8, 192.168.1.1\" {key}")));
        assert!(super::line_opens_a_shell(&format!("no-port-forwarding,no-pty {key}")));
        assert!(super::line_opens_a_shell(&format!("{key} command=\"x\"")));
        assert!(!super::line_opens_a_shell(&format!(
            "no-port-forwarding,command=\"echo 'Please login as the user \\\"ubuntu\\\"';exit 142\" {key}"
        )));
        assert!(!super::line_opens_a_shell(&format!("Command=\"/bin/backup\" {key}")));
        assert!(!super::line_opens_a_shell("# ssh-ed25519 AAAA"));
        assert!(!super::line_opens_a_shell("   "));
    }

    #[test]
    fn effective_config_keeps_root_login_no_distinct() {
        let e = parse_effective("port 22\npermitrootlogin no\nchanneltimeout none\n");
        assert_eq!(e.permit_root_login, "no");
        assert!(e.password_auth);
        assert_eq!(e.idle_timeout_minutes, 0);
    }

    #[test]
    fn channel_timeout_forms() {
        assert_eq!(session_timeout_minutes(&["agent-connection=1m session=1h30m"]), 90);
        assert_eq!(session_timeout_minutes(&["*=90"]), 2);
        assert_eq!(session_timeout_minutes(&["global=5m"]), 0);
        assert_eq!(parse_sshd_time("1w"), Some(604_800));
        assert_eq!(parse_sshd_time("none"), None);
    }

    #[test]
    fn set_directive_replaces_appends_and_removes() {
        let body = "# header\nPort 22\nPasswordAuthentication yes\nport 2200\n";
        assert_eq!(
            set_directive(body, "Port", Some("2222")),
            "# header\nPort 2222\nPasswordAuthentication yes\n"
        );
        assert_eq!(
            set_directive(body, "PermitRootLogin", Some("no")),
            "# header\nPort 22\nPasswordAuthentication yes\nport 2200\nPermitRootLogin no\n"
        );
        assert_eq!(
            set_directive(body, "Port", None),
            "# header\nPasswordAuthentication yes\n"
        );
    }

    #[test]
    fn comment_out_leaves_comments_and_other_keys() {
        let body = "Include /etc/ssh/sshd_config.d/*.conf\n#Port 22\nPort 22\nPortless yes\n";
        let out = comment_out_directive(body, "Port");
        assert!(out.starts_with("Include /etc/ssh/sshd_config.d/*.conf\n#Port 22\n#Port 22 # moved"));
        assert!(out.ends_with("Portless yes\n"));
    }

    const TWO_BLOCKS: &str = "Host github_a\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/github_a\n  IdentitiesOnly yes\n\nHost github_b\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/github_b\n  IdentitiesOnly yes\n";

    #[test]
    fn strips_leading_block() {
        let (out, removed) = strip_host_block(TWO_BLOCKS, "github_a");
        assert!(removed);
        assert_eq!(
            out,
            "Host github_b\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/github_b\n  IdentitiesOnly yes\n"
        );
    }

    #[test]
    fn strips_trailing_block_and_blank_separator() {
        let (out, removed) = strip_host_block(TWO_BLOCKS, "github_b");
        assert!(removed);
        assert_eq!(
            out,
            "Host github_a\n  HostName github.com\n  User git\n  IdentityFile ~/.ssh/github_a\n  IdentitiesOnly yes\n"
        );
    }

    #[test]
    fn noop_when_alias_absent() {
        let (out, removed) = strip_host_block(TWO_BLOCKS, "github_c");
        assert!(!removed);
        assert_eq!(out, TWO_BLOCKS);
    }

    #[test]
    fn leaves_multi_alias_host_lines_alone() {
        let body = "Host github_a github_b\n  HostName github.com\n";
        let (out, removed) = strip_host_block(body, "github_a");
        assert!(!removed);
        assert_eq!(out, body);
    }

    #[test]
    fn matches_host_keyword_case_insensitively() {
        let body = "host github_a\n  HostName github.com\n\nHost other\n  HostName example.com\n";
        let (out, removed) = strip_host_block(body, "github_a");
        assert!(removed);
        assert_eq!(out, "Host other\n  HostName example.com\n");
    }

    #[test]
    fn whole_file_block_leaves_empty_body() {
        let body = "Host solo\n  HostName github.com\n  User git\n";
        let (out, removed) = strip_host_block(body, "solo");
        assert!(removed);
        assert_eq!(out, "");
    }

    #[test]
    fn block_ends_at_match_keyword() {
        let body = "Host gone\n  HostName github.com\nMatch all\n  Compression yes\n";
        let (out, removed) = strip_host_block(body, "gone");
        assert!(removed);
        assert_eq!(out, "Match all\n  Compression yes\n");
    }

    #[test]
    fn empty_config_is_noop() {
        let (out, removed) = strip_host_block("", "anything");
        assert!(!removed);
        assert_eq!(out, "");
    }

    fn scratch_ssh_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ssh-keys-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn keygen(dir: &std::path::Path, name: &str, comment: &str) -> String {
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
            .arg(dir.join(name))
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read_to_string(dir.join(format!("{name}.pub")))
            .unwrap()
            .trim()
            .to_string()
    }

    #[tokio::test]
    async fn the_key_list_says_which_lines_open_a_shell() {
        let dir = scratch_ssh_dir();
        let (own, forced) = (keygen(&dir, "own", "laptop"), keygen(&dir, "forced", "cloud"));
        for name in ["own", "own.pub", "forced", "forced.pub"] {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        let file = dir.join("authorized_keys");
        std::fs::write(&file, format!("{own}\ncommand=\"echo no\" {forced}\nnot a key\n")).unwrap();
        let rows = super::list_rows(&file, &dir).await.unwrap();
        let seen: Vec<(bool, bool)> = rows.iter().map(|r| (r.authorized, r.opens_shell)).collect();
        assert_eq!(seen, [(true, true), (true, false), (true, false)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_port_with_only_an_open_session_can_be_listened_on_again() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(super::port_is_taken(port));
        let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_session, _) = listener.accept().unwrap();
        drop(listener);
        assert!(!super::port_is_taken(port));
    }

    #[test]
    fn an_added_key_is_exactly_one_line() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGh laptop";
        assert_eq!(super::authorized_line(&format!("  {key}\n"), "").unwrap(), key);
        assert_eq!(
            super::authorized_line(key, "work").unwrap(),
            format!("{key} work")
        );
        let second = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEv intruder";
        assert!(super::authorized_line(&format!("{key}\n{second}"), "").is_err());
        assert!(super::authorized_line(&format!("{key}\r{second}"), "").is_err());
        assert!(super::authorized_line(key, &format!("work\n{second}")).is_err());
        assert!(super::authorized_line("ssh-ed25519", "").is_err());
    }

    #[test]
    fn keypair_names_leave_the_files_ssh_uses_alone() {
        assert!(super::is_keypair_name("github_vps_panel"));
        assert!(super::is_keypair_name("id_ed25519"));
        for bad in ["config", "authorized_keys", "known_hosts", "a", "Bad.Name", "../x"] {
            assert!(!super::is_keypair_name(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_not_taken_for_an_empty_one() {
        let dir = scratch_ssh_dir();
        assert_eq!(super::read_user_file(&dir.join("missing")).await.unwrap(), "");

        let ak = dir.join("authorized_keys");
        std::fs::write(&ak, b"ssh-ed25519 AAAA jos\xe9@laptop\n").unwrap();
        assert!(super::read_user_file(&ak).await.is_err());

        if !nix::unistd::getuid().is_root() {
            std::fs::write(dir.join("secret"), "root only\n").unwrap();
            std::os::unix::fs::symlink(dir.join("secret"), dir.join("config")).unwrap();
            assert!(super::read_user_file(&dir.join("config")).await.is_err());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn drops_a_line_ssh_keygen_cannot_read_by_its_list_id() {
        let dir = scratch_ssh_dir();
        let ak = dir.join("authorized_keys");
        std::fs::write(&ak, "# keys\nnot a key at all\n").unwrap();
        assert!(!super::drop_authorized_line(&ak, "line-1").await.unwrap());
        assert!(super::drop_authorized_line(&ak, "line-2").await.unwrap());
        assert_eq!(std::fs::read_to_string(&ak).unwrap(), "# keys\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn lists_login_keys_then_keypairs_that_do_not_log_in() {
        let dir = scratch_ssh_dir();
        let login = keygen(&dir, "login_key", "login_key@root");
        let pasted = keygen(&dir, "pasted", "laptop");
        std::fs::remove_file(dir.join("pasted")).unwrap();
        std::fs::remove_file(dir.join("pasted.pub")).unwrap();
        let deploy = keygen(&dir, "github_vps_panel", "github_vps_panel");
        keygen(&dir, "Bad.Name", "bad name");
        keygen(&dir, "orphan", "orphan");
        std::fs::remove_file(dir.join("orphan")).unwrap();
        let ak = dir.join("authorized_keys");
        std::fs::write(&ak, format!("{login}\n# a comment\n{pasted}\n")).unwrap();

        let rows = super::list_rows(&ak, &dir).await.unwrap();
        let summary: Vec<(&str, Option<&str>, bool)> = rows
            .iter()
            .map(|r| (r.comment.as_str(), r.keypair_name.as_deref(), r.authorized))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("login_key@root", Some("login_key"), true),
                ("laptop", None, true),
                ("github_vps_panel", Some("github_vps_panel"), false),
            ]
        );
        assert_eq!(rows[2].key_type, "ssh-ed25519");

        let line = |fp: String| {
            let (ak, dir) = (ak.clone(), dir.clone());
            async move { super::public_key_line(&ak, &dir, &fp).await.unwrap() }
        };
        assert_eq!(line(rows[1].fingerprint.clone()).await, Some(pasted));
        assert_eq!(line(rows[2].fingerprint.clone()).await, Some(deploy));
        assert_eq!(line("SHA256:unknown".into()).await, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_key_already_in_the_file_is_found_whatever_its_comment() {
        let dir = scratch_ssh_dir();
        let a = keygen(&dir, "a", "laptop");
        let b = keygen(&dir, "b", "phone");
        let body = format!("# keys\nfrom=\"10.0.0.0/8\" {a}\nnot a key\n");
        let again = a.replace("laptop", "work laptop");
        let fp = super::fingerprint(&again).await.unwrap();
        assert!(super::has_key_with_fingerprint(&body, &fp).await);
        let other = super::fingerprint(&b).await.unwrap();
        assert!(!super::has_key_with_fingerprint(&body, &other).await);
        assert!(!super::has_key_with_fingerprint("", &fp).await);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn only_a_key_that_opens_a_shell_counts_as_a_way_in() {
        let dir = scratch_ssh_dir();
        let key = keygen(&dir, "a", "laptop");
        let ak = dir.join("authorized_keys");
        let files = [dir.join("missing"), ak.clone()];
        let elsewhere = std::collections::HashMap::new();
        std::fs::write(&ak, format!("# {key}\nnot a key\ncommand=\"echo no\" {key}\n")).unwrap();
        assert_eq!(super::login_key(&files, &elsewhere).await, Way::No);
        let mut body = b"ssh-ed25519 AAAA jos\xe9@laptop\n".to_vec();
        body.extend_from_slice(format!("no-pty {key}\n").as_bytes());
        std::fs::write(&ak, body).unwrap();
        assert_eq!(super::login_key(&files, &elsewhere).await, Way::Yes);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn drops_only_a_matching_line_and_writes_only_then() {
        let dir = scratch_ssh_dir();
        let a = keygen(&dir, "a", "a");
        let b = keygen(&dir, "b", "b");
        let ak = dir.join("authorized_keys");
        std::fs::write(&ak, format!("{a}\n{b}\n")).unwrap();
        let rows = super::list_rows(&ak, &dir).await.unwrap();

        assert!(super::drop_authorized_line(&ak, &rows[0].fingerprint).await.unwrap());
        assert_eq!(std::fs::read_to_string(&ak).unwrap(), format!("{b}\n"));
        assert!(!super::drop_authorized_line(&ak, &rows[0].fingerprint).await.unwrap());
        assert_eq!(std::fs::read_to_string(&ak).unwrap(), format!("{b}\n"));

        let none = dir.join("none");
        assert!(!super::drop_authorized_line(&none, &rows[1].fingerprint).await.unwrap());
        assert!(!none.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_doubtful_way_in_is_not_as_good_as_a_sure_one() {
        let doubtful = |uid| super::LoginAccount { key: Way::Maybe, ..account(uid, true, false) };
        let open = policy(true, "yes");
        let why = lockout_reason(&open, &policy(false, "yes"), &[doubtful(0)]).unwrap();
        assert!(why.contains("may not be able to log in"), "{why}");
        assert!(lockout_reason(&open, &policy(false, "yes"), &[doubtful(0), account(1000, false, true)]).is_none());
        assert!(lockout_reason(&policy(false, "yes"), &policy(false, "prohibit-password"), &[doubtful(0)]).is_none());

        let barred = super::LoginAccount { allowed: Way::No, ..account(1000, true, true) };
        assert!(lockout_reason(&open, &policy(true, "no"), &[account(0, true, true), barred]).is_some());
        let keys_off = super::LoginPolicy { keys: false, ..policy(false, "yes") };
        assert!(lockout_reason(&open, &keys_off, &[account(0, true, true)]).is_some());
    }

    #[test]
    fn allow_and_deny_rules_of_sshd_are_followed() {
        let allowed = |dump: &str, name: &str, groups: &[&str]| {
            let groups: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
            super::allowed_by_rules(&parse_effective(dump), name, &groups)
        };
        assert_eq!(allowed("", "ana", &[]), Way::Yes);
        assert_eq!(allowed("allowusers root\nallowusers an?\n", "ana", &[]), Way::Yes);
        assert_eq!(allowed("allowusers root\n", "ana", &[]), Way::No);
        assert_eq!(allowed("allowusers ana@203.0.113.*\n", "ana", &[]), Way::Maybe);
        assert_eq!(allowed("allowusers *@*\n", "ana", &[]), Way::Yes);
        assert_eq!(allowed("denyusers a*\n", "ana", &[]), Way::No);
        assert_eq!(allowed("denyusers ana@198.51.100.4\n", "ana", &[]), Way::Maybe);
        assert_eq!(allowed("allowgroups ssh-*\n", "ana", &["users", "ssh-login"]), Way::Yes);
        assert_eq!(allowed("allowgroups ssh-*\n", "ana", &["users"]), Way::No);
        assert_eq!(allowed("denygroups users\n", "ana", &["users"]), Way::No);
        assert!(!parse_effective("pubkeyauthentication no\n").keys_on);
        assert!(parse_effective("").keys_on);
    }

    #[test]
    fn expired_and_certificate_lines_do_not_open_a_shell() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGh laptop";
        for (options, opens) in [
            ("expiry-time=\"19990101\"", false),
            ("no-pty,expiry-time=\"199901010000Z\"", false),
            ("expiry-time=\"soon\"", false),
            ("expiry-time=\"29990101\"", true),
            ("expiry-time=\"29990101120000Z\",no-pty", true),
            ("cert-authority,principals=\"a,b\"", false),
            ("environment=\"NOTE=x, command=y\"", true),
        ] {
            assert_eq!(super::line_opens_a_shell(&format!("{options} {key}")), opens, "{options}");
        }
    }

    #[test]
    fn type_and_comment_are_read_past_options_and_tabs() {
        let parts = |line: &str| super::key_type_and_comment(line);
        let is = |t: &str, c: &str| (t.to_string(), c.to_string());
        assert_eq!(parts("ssh-ed25519 AAAA my  laptop"), is("ssh-ed25519", "my  laptop"));
        assert_eq!(parts("ssh-rsa\tAAAA\twork"), is("ssh-rsa", "work"));
        assert_eq!(parts("ssh-rsa  AAAA"), is("ssh-rsa", ""));
        assert_eq!(
            parts("command=\"echo \\\"ssh-x y\\\"\",no-pty ecdsa-sha2-nistp256 AAAA build box"),
            is("ecdsa-sha2-nistp256", "build box")
        );
    }

    #[test]
    fn address_families_of_listening_sockets() {
        let of = |lines: &[&str]| super::families(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>());
        assert_eq!(of(&["LISTEN 0 128 0.0.0.0:22 0.0.0.0:*"]), (true, false));
        assert_eq!(of(&["LISTEN 0 128 0.0.0.0:22 0.0.0.0:*", "LISTEN 0 128 [::]:22 [::]:*"]), (true, true));
        assert_eq!(of(&["LISTEN 0 4096 *:22 *:*"]), (true, true));
        assert_eq!(of(&[]), (false, false));
    }

    #[test]
    fn user_names_of_32_characters_are_accepted() {
        assert!(super::is_safe_user(&"a".repeat(32)));
        assert!(!super::is_safe_user(&"a".repeat(33)));
        assert!(!super::is_safe_user("../root"));
    }

    #[tokio::test]
    async fn a_key_kept_on_the_server_is_only_a_doubtful_way_in() {
        let dir = scratch_ssh_dir();
        let deploy = keygen(&dir, "deploy", "deploy");
        let laptop = keygen(&dir, "laptop", "laptop");
        std::fs::remove_file(dir.join("laptop")).unwrap();
        let here = super::scan_pub_files(&dir).await;
        assert_eq!(super::key_way(&deploy, &here).await, Way::Maybe);
        assert_eq!(super::key_way(&format!("{deploy}\n{laptop}\n"), &here).await, Way::Yes);
        assert_eq!(super::key_way(&format!("from=\"203.0.113.7\" {laptop}"), &here).await, Way::Maybe);
        assert_eq!(super::key_way("", &here).await, Way::No);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_list_that_cannot_be_read_is_an_error_and_odd_lines_are_not_shown() {
        let dir = scratch_ssh_dir();
        let ak = dir.join("authorized_keys");
        std::fs::create_dir(&ak).unwrap();
        assert!(super::list_rows(&ak, &dir).await.is_err());
        std::fs::remove_dir(&ak).unwrap();
        assert!(super::list_rows(&ak, &dir).await.unwrap().is_empty());
        std::fs::write(&ak, "# keys\nsome other text\n").unwrap();
        let rows = super::list_rows(&ak, &dir).await.unwrap();
        assert_eq!((rows[0].fingerprint.as_str(), rows[0].comment.as_str()), ("line-2", "line 2 is not a key"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_file_changed_since_it_was_opened_is_not_overwritten() {
        let dir = scratch_ssh_dir();
        let file = dir.join("config");
        let body = |seen: Option<&str>, force| super::UpdateKeyBody {
            content: "new".into(),
            seen: seen.map(super::mark_of),
            force,
        };
        assert!(super::refuse_changed_file(&body(Some(""), false), &file).await.is_ok());
        std::fs::write(&file, "now").unwrap();
        assert!(super::refuse_changed_file(&body(Some("now"), false), &file).await.is_ok());
        assert!(super::refuse_changed_file(&body(Some("then"), false), &file).await.is_err());
        assert!(super::refuse_changed_file(&body(Some("then"), true), &file).await.is_err());
        assert!(super::refuse_changed_file(&body(None, false), &file).await.is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_replaced_private_key_brings_its_public_half() {
        let dir = scratch_ssh_dir();
        let a = keygen(&dir, "a", "deploy@root");
        let b = keygen(&dir, "b", "");
        let private = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(super::matching_public_key(&private("a"), &a).await, None);
        let line = super::matching_public_key(&private("b"), &a).await.unwrap();
        assert_eq!(super::fingerprint(&line).await.unwrap(), super::fingerprint(&b).await.unwrap());
        assert!(line.ends_with(" deploy@root"));
        assert_eq!(super::matching_public_key("-----BEGIN X-----\n", &a).await, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
