use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::ipc::tasks::{TaskHandle, TaskTracker};
use crate::ipc::TaskAccepted;
use crate::state::AppState;
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::fs;
use tokio::process::Command;
use tokio::sync::Notify;

const KEYRING: &str = "/usr/share/keyrings/tailscale-archive-keyring.gpg";
const SOURCES_LIST: &str = "/etc/apt/sources.list.d/tailscale.list";
const FORWARDING_CONF: &str = "/etc/sysctl.d/99-vps-panel-tailscale.conf";
const FORWARDING: &str = "# Managed by vps-panel: IP forwarding for the Tailscale exit node (Apps > Tailscale).\n\
net.ipv4.ip_forward = 1\n\
net.ipv6.conf.all.forwarding = 1\n";
const ADMIN_MACHINES: &str = "https://login.tailscale.com/admin/machines";

pub(crate) const LOGIN_KIND: &str = "tailscale:up";
const LOGIN_WAIT: Duration = Duration::from_secs(15 * 60);
const READ_TIMEOUT: Duration = Duration::from_secs(8);
const CLI_TIMEOUT: Duration = Duration::from_secs(45);

struct Login {
    task_id: String,
    cancel: Arc<Notify>,
    auth_url: Option<String>,
}

static LOGIN: Mutex<Option<Login>> = Mutex::new(None);
static LOGIN_START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn install(task: TaskHandle) {
    match install_steps(&task).await {
        Ok(()) => {
            task.log("Tailscale installed. Next: Log in on the Tailscale card to add this server to your tailnet.");
            task.finish(true);
        }
        Err(e) => {
            task.log(e);
            task.finish(false);
        }
    }
}

async fn install_steps(task: &TaskHandle) -> Result<(), String> {
    let os = fs::read_to_string("/etc/os-release")
        .await
        .map_err(|e| format!("cannot read /etc/os-release: {e}"))?;
    let (distro, codename) = apt_release(&os).ok_or_else(|| {
        "Tailscale's apt repository covers Ubuntu and Debian; /etc/os-release names neither \
         (or no release codename)"
            .to_string()
    })?;
    let base = format!("https://pkgs.tailscale.com/stable/{distro}");
    let key_url = format!("{base}/{codename}.noarmor.gpg");

    task.log(format!("[1/5] {distro} {codename}: Tailscale's signing key -> {KEYRING}"));
    let tmp = tempfile::NamedTempFile::new().map_err(|e| format!("temp file: {e}"))?;
    let tmp_path = tmp.path().to_string_lossy().into_owned();
    let args = ["-fsSL", "--proto", "=https", "--max-time", "120", "-o", tmp_path.as_str(), key_url.as_str()];
    task.log(format!("$ curl {}", args.join(" ")));
    let code = exec::run_streaming("curl", args, |l| task.log(l.to_string()))
        .await
        .map_err(|e| format!("curl: {e}"))?;
    if code != 0 {
        return Err(format!(
            "could not download {key_url} (curl exit {code}). If this release is too new or too \
             old for Tailscale's repository, check {base}/"
        ));
    }
    let key = fs::read(tmp.path()).await.map_err(|e| format!("read {tmp_path}: {e}"))?;
    if !looks_like_pgp_key(&key) {
        return Err(format!("{key_url} did not return an OpenPGP key"));
    }
    fs_atomic::write(Path::new(KEYRING), &key, 0o644)
        .await
        .map_err(|e| format!("write {KEYRING}: {e}"))?;

    task.log(format!("[2/5] {SOURCES_LIST}"));
    fs_atomic::write(Path::new(SOURCES_LIST), sources_list(distro, &codename).as_bytes(), 0o644)
        .await
        .map_err(|e| format!("write {SOURCES_LIST}: {e}"))?;

    let steps: [&[&str]; 3] = [
        &["apt-get", "update"],
        &["apt-get", "install", "-y", "tailscale"],
        &["systemctl", "enable", "--now", "tailscaled"],
    ];
    for (i, step) in steps.iter().enumerate() {
        task.log(format!("[{}/5] $ {}", i + 3, step.join(" ")));
        let code = exec::run_streaming_envs(
            step[0],
            step[1..].iter().copied(),
            [("DEBIAN_FRONTEND", "noninteractive")],
            |l| task.log(l.to_string()),
        )
        .await
        .map_err(|e| format!("{}: {e}", step[0]))?;
        if code != 0 {
            return Err(format!("`{}` exited with code {code}", step.join(" ")));
        }
    }
    Ok(())
}

fn apt_release(os_release: &str) -> Option<(&'static str, String)> {
    let field = |key: &str| {
        os_release.lines().find_map(|l| {
            let v = l.strip_prefix(key)?.strip_prefix('=')?;
            Some(v.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase())
        })
    };
    let id = field("ID").unwrap_or_default();
    let like = field("ID_LIKE").unwrap_or_default();
    let (distro, codename) = if id == "ubuntu" {
        ("ubuntu", field("VERSION_CODENAME").or_else(|| field("UBUNTU_CODENAME")))
    } else if id == "debian" {
        ("debian", field("VERSION_CODENAME"))
    } else if like.split_whitespace().any(|w| w == "ubuntu") {
        ("ubuntu", field("UBUNTU_CODENAME"))
    } else {
        return None;
    };
    let codename = codename.filter(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_lowercase()))?;
    Some((distro, codename))
}

fn sources_list(distro: &str, codename: &str) -> String {
    format!(
        "# Tailscale packages for {distro} {codename}\n\
         deb [signed-by={KEYRING}] https://pkgs.tailscale.com/stable/{distro} {codename} main\n"
    )
}

fn looks_like_pgp_key(b: &[u8]) -> bool {
    if b.len() < 64 || b.len() > 1 << 20 {
        return false;
    }
    let h = b[0];
    match h & 0xC0 {
        0x80 => (h >> 2) & 0x0F == 6,
        0xC0 => h & 0x3F == 6,
        _ => false,
    }
}

#[derive(Serialize, Default)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub daemon: String,
    pub server_hostname: String,
    pub backend_state: Option<String>,
    pub auth_url: Option<String>,
    pub login_task: Option<String>,
    pub node: Option<Node>,
    pub tailnet: Option<String>,
    pub user: Option<String>,
    pub peers: Vec<Node>,
    pub health: Vec<String>,
    pub prefs: Option<Prefs>,
    pub error: Option<String>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    pub dns_name: String,
    pub ips: Vec<String>,
    pub os: String,
    pub online: bool,
    pub last_seen: Option<String>,
    pub exit_node: bool,
    pub exit_node_option: bool,
}

#[derive(Serialize, Debug, PartialEq, Default)]
pub struct Prefs {
    pub hostname: String,
    pub ssh: bool,
    pub accept_routes: bool,
    pub accept_dns: bool,
    pub exit_node: bool,
    pub advertised_routes: Vec<String>,
    pub shields_up: bool,
}

pub async fn status() -> Json<TailscaleStatus> {
    Json(read_all().await)
}

async fn read_all() -> TailscaleStatus {
    let unit = daemon_unit().await;
    let (status, prefs, daemon) = tokio::join!(
        tailscale(&["status", "--json"], READ_TIMEOUT),
        tailscale(&["debug", "prefs"], READ_TIMEOUT),
        is_active(unit),
    );
    let server_hostname = fs::read_to_string("/proc/sys/kernel/hostname")
        .await
        .map(|h| h.trim().to_string())
        .unwrap_or_default();
    let mut out = TailscaleStatus { daemon, server_hostname, ..Default::default() };
    match status {
        Err(e) if e.kind() == ErrorKind::NotFound => return out,
        Err(e) => {
            out.installed = true;
            out.error = Some(e.to_string());
        }
        Ok(o) => {
            out.installed = true;
            match serde_json::from_str::<Value>(&o.stdout) {
                Ok(v) => apply_status(&v, &mut out),
                Err(_) => out.error = Some(first_line(&o.stderr, &o.stdout)),
            }
        }
    }
    if let Ok(o) = prefs {
        if let Ok(v) = serde_json::from_str::<Value>(&o.stdout) {
            out.prefs = Some(parse_prefs(&v));
        }
    }
    match LOGIN.lock().unwrap().as_ref() {
        Some(l) => {
            out.login_task = Some(l.task_id.clone());
            if out.auth_url.is_none() {
                out.auth_url = l.auth_url.clone();
            }
        }
        None => out.auth_url = None,
    }
    if !matches!(out.backend_state.as_deref(), None | Some("NeedsLogin") | Some("NoState")) {
        out.auth_url = None;
    }
    out
}

fn apply_status(v: &Value, out: &mut TailscaleStatus) {
    out.backend_state = text(&v["BackendState"]);
    out.auth_url = text(&v["AuthURL"]);
    out.version = text(&v["Version"]).map(|s| s.split('-').next().unwrap_or_default().to_string());
    out.tailnet = text(&v["CurrentTailnet"]["Name"]);
    out.health = strings(&v["Health"]);
    let me = &v["Self"];
    if me.is_object() {
        let node = node(me);
        if !node.ips.is_empty() || !node.dns_name.is_empty() {
            out.node = Some(node);
        }
        if let Some(id) = me["UserID"].as_i64().filter(|id| *id != 0) {
            out.user = text(&v["User"][id.to_string()]["LoginName"]);
        }
    }
    let mut peers: Vec<Node> = v["Peer"]
        .as_object()
        .map(|m| m.values().map(node).collect())
        .unwrap_or_default();
    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out.peers = peers;
}

fn node(p: &Value) -> Node {
    let online = p["Online"].as_bool().unwrap_or(false);
    Node {
        name: text(&p["HostName"]).unwrap_or_default(),
        dns_name: text(&p["DNSName"]).unwrap_or_default().trim_end_matches('.').to_string(),
        ips: strings(&p["TailscaleIPs"]),
        os: text(&p["OS"]).unwrap_or_default(),
        online,
        last_seen: text(&p["LastSeen"]).filter(|s| !online && !s.starts_with("0001-")),
        exit_node: p["ExitNode"].as_bool().unwrap_or(false),
        exit_node_option: p["ExitNodeOption"].as_bool().unwrap_or(false),
    }
}

fn parse_prefs(v: &Value) -> Prefs {
    let routes = strings(&v["AdvertiseRoutes"]);
    let is_default = |r: &String| r == "0.0.0.0/0" || r == "::/0";
    Prefs {
        hostname: text(&v["Hostname"]).unwrap_or_default(),
        ssh: v["RunSSH"].as_bool().unwrap_or(false),
        accept_routes: v["RouteAll"].as_bool().unwrap_or(false),
        accept_dns: v["CorpDNS"].as_bool().unwrap_or(false),
        exit_node: routes.iter().any(|r| r == "0.0.0.0/0") && routes.iter().any(|r| r == "::/0"),
        advertised_routes: routes.iter().filter(|r| !is_default(r)).cloned().collect(),
        shields_up: v["ShieldsUp"].as_bool().unwrap_or(false),
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(text).collect())
        .unwrap_or_default()
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Options {
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub ssh: bool,
    #[serde(default)]
    pub accept_routes: bool,
    #[serde(default)]
    pub accept_dns: bool,
    #[serde(default)]
    pub exit_node: bool,
}

#[derive(Deserialize)]
pub struct LoginReq {
    #[serde(flatten)]
    pub options: Options,
    #[serde(default)]
    pub auth_key: String,
}

#[derive(Serialize)]
pub struct Steps {
    pub steps: Vec<String>,
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> AgentResult<Json<TaskAccepted>> {
    start_login(&state.tasks, req).await.map(Json)
}

async fn start_login(tasks: &TaskTracker, req: LoginReq) -> AgentResult<TaskAccepted> {
    let mut options = req.options;
    options.hostname = check_hostname(&options.hostname).map_err(AgentError::Invalid)?;
    let auth_key = check_auth_key(&req.auth_key).map_err(AgentError::Invalid)?;
    let now = read_all().await;
    if !now.installed {
        return Err(AgentError::Conflict("Tailscale is not installed".into()));
    }
    if let Some(s) = now.backend_state.as_deref() {
        refuse_login_in(s)?;
    }

    let _one_at_a_time = LOGIN_START.lock().await;
    cancel_login().await;
    let task = tasks.create(LOGIN_KIND);
    let task_id = task.id.clone();
    let cancel = Arc::new(Notify::new());
    *LOGIN.lock().unwrap() = Some(Login {
        task_id: task_id.clone(),
        cancel: cancel.clone(),
        auth_url: None,
    });
    tokio::spawn(run_login(task, cancel, options, auth_key));
    Ok(TaskAccepted { task_id })
}

fn refuse_login_in(backend_state: &str) -> AgentResult<()> {
    match backend_state {
        "Running" | "Starting" | "Stopped" | "NeedsMachineAuth" => Err(AgentError::Conflict(format!(
            "this server is already logged in to Tailscale ({backend_state}); log out first to use another account"
        ))),
        _ => Ok(()),
    }
}

enum Outcome {
    Connected,
    NeedsApproval,
    CliExit(i32),
    CliError(String),
    Cancelled,
    TimedOut,
}

async fn run_login(task: TaskHandle, cancel: Arc<Notify>, options: Options, auth_key: Option<String>) {
    task.start();
    let forwarded_before = fs::try_exists(FORWARDING_CONF).await.unwrap_or(true);
    let ok = login_steps(&task, &cancel, &options, auth_key.as_deref()).await;
    if !ok && !forwarded_before {
        let status = read_status().await;
        if !is_logged_in(status.as_ref().and_then(|v| v["BackendState"].as_str())) {
            let mut steps = Vec::new();
            remove_forwarding(Path::new(FORWARDING_CONF), &mut steps).await;
            steps.into_iter().for_each(|s| task.log(s));
        }
    }
    {
        let mut login = LOGIN.lock().unwrap();
        if login.as_ref().is_some_and(|l| l.task_id == task.id) {
            *login = None;
        }
    }
    task.finish(ok);
}

async fn login_steps(task: &TaskHandle, cancel: &Notify, o: &Options, auth_key: Option<&str>) -> bool {
    let mut steps = Vec::new();
    let prepared = prepare_login(o, &mut steps).await;
    for s in steps.drain(..) {
        task.log(s);
    }
    let before = match prepared {
        Ok(v) => v,
        Err(e) => {
            task.log(e.to_string());
            return false;
        }
    };
    let key_file = match auth_key.map(write_key_file).transpose() {
        Ok(f) => f,
        Err(e) => {
            task.log(format!("could not hand the auth key to tailscale: {e}"));
            return false;
        }
    };
    let reauth = before["HaveNodeKey"].as_bool() == Some(true)
        && before["BackendState"].as_str() == Some("NeedsLogin");
    let args = up_args(o, key_file.as_ref().map(|f| f.path()), reauth);
    let Some(bin) = cli_path() else {
        task.log("Tailscale is not installed.");
        return false;
    };
    let bin = bin.to_string_lossy().into_owned();
    task.log(format!("$ tailscale {}", args.join(" ")));
    if auth_key.is_none() {
        task.log("Waiting for someone to open the login link (up to 15 minutes)...");
    }

    let mut links = LinkWatcher::default();
    let outcome = tokio::select! {
        r = exec::run_streaming(&bin, args.iter(), |line: &str| {
            task.log(line.to_string());
            if let Some(url) = links.feed(line) {
                if let Some(l) = LOGIN.lock().unwrap().as_mut().filter(|l| l.task_id == task.id) {
                    l.auth_url = Some(url);
                }
            }
        }) => match r {
            Ok(0) => Outcome::Connected,
            Ok(code) => Outcome::CliExit(code),
            Err(e) => Outcome::CliError(e.to_string()),
        },
        o = logged_in() => o,
        _ = cancel.notified() => Outcome::Cancelled,
        _ = tokio::time::sleep(LOGIN_WAIT) => Outcome::TimedOut,
    };
    drop(key_file);

    let mut steps = Vec::new();
    let ok = match outcome {
        Outcome::Connected => {
            let now = read_all().await;
            match now.node {
                Some(n) => task.log(format!(
                    "Connected: {} ({}){}",
                    if n.dns_name.is_empty() { &n.name } else { &n.dns_name },
                    n.ips.join(", "),
                    now.tailnet.map(|t| format!(" in {t}")).unwrap_or_default()
                )),
                None => task.log("Connected."),
            }
            if o.exit_node {
                task.log(format!(
                    "Exit node offered: approve it at {ADMIN_MACHINES} (this server > Edit route settings)."
                ));
            }
            true
        }
        Outcome::NeedsApproval => {
            task.log(format!(
                "Logged in. This tailnet approves new machines by hand: an admin approves this server at {ADMIN_MACHINES}."
            ));
            true
        }
        Outcome::CliExit(code) => {
            task.log(format!("tailscale up exited with code {code}"));
            false
        }
        Outcome::CliError(e) => {
            task.log(format!("tailscale up: {e}"));
            false
        }
        Outcome::Cancelled => {
            task.log("Stopped: another login was started, or Log out was clicked.");
            false
        }
        Outcome::TimedOut => {
            task.log("Nobody logged in within 15 minutes. Click Log in again for a new link.");
            false
        }
    };
    if ok && !o.exit_node {
        release_forwarding(&mut steps).await;
    }
    for s in steps {
        task.log(s);
    }
    ok
}

async fn prepare_login(o: &Options, steps: &mut Vec<String>) -> AgentResult<Value> {
    ensure_daemon(steps).await?;
    let mut status = read_status().await;
    for _ in 0..10 {
        if status.as_ref().is_some_and(|v| v["BackendState"].as_str() != Some("NoState")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        status = read_status().await;
    }
    let status = status.ok_or_else(|| AgentError::Conflict("tailscaled does not answer".into()))?;
    if let Some(s) = status["BackendState"].as_str() {
        refuse_login_in(s)?;
    }
    if o.exit_node {
        ensure_forwarding(steps).await?;
    }
    Ok(status)
}

fn is_logged_in(state: Option<&str>) -> bool {
    matches!(state, Some("Running" | "NeedsMachineAuth"))
}

async fn logged_in() -> Outcome {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match read_status().await.as_ref().and_then(|v| v["BackendState"].as_str()) {
            Some("Running") => return Outcome::Connected,
            Some("NeedsMachineAuth") => return Outcome::NeedsApproval,
            _ => {}
        }
    }
}

async fn cancel_login() -> bool {
    let Some((id, cancel)) = LOGIN
        .lock()
        .unwrap()
        .as_ref()
        .map(|l| (l.task_id.clone(), l.cancel.clone()))
    else {
        return false;
    };
    cancel.notify_one();
    for _ in 0..100 {
        if LOGIN.lock().unwrap().as_ref().is_none_or(|l| l.task_id != id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

fn up_args(o: &Options, key_file: Option<&Path>, reauth: bool) -> Vec<String> {
    let mut a = vec![
        "up".to_string(),
        "--reset".to_string(),
        format!("--timeout={}s", LOGIN_WAIT.as_secs()),
    ];
    a.extend(option_flags(o, false));
    if reauth {
        a.push("--force-reauth".into());
    }
    if let Some(p) = key_file {
        a.push(format!("--auth-key=file:{}", p.display()));
    }
    a
}

fn option_flags(o: &Options, hostname_always: bool) -> Vec<String> {
    let mut a = Vec::new();
    if hostname_always || !o.hostname.is_empty() {
        a.push(format!("--hostname={}", o.hostname));
    }
    a.push(format!("--ssh={}", o.ssh));
    a.push(format!("--accept-routes={}", o.accept_routes));
    a.push(format!("--accept-dns={}", o.accept_dns));
    a.push(format!("--advertise-exit-node={}", o.exit_node));
    a
}

#[derive(Default)]
struct LinkWatcher {
    armed: bool,
}

impl LinkWatcher {
    fn feed(&mut self, line: &str) -> Option<String> {
        let t = line.trim();
        if t.is_empty() {
            return None;
        }
        if t == "To authenticate, visit:" {
            self.armed = true;
            return None;
        }
        let hit = self.armed && t.starts_with("https://") && !t.contains(char::is_whitespace);
        self.armed = false;
        hit.then(|| t.to_string())
    }
}

fn write_key_file(key: &str) -> std::io::Result<tempfile::NamedTempFile> {
    let dir = Path::new("/run/vps-panel");
    let mut b = tempfile::Builder::new();
    b.prefix("tailscale-authkey-");
    let mut f = if dir.is_dir() { b.tempfile_in(dir)? } else { b.tempfile()? };
    use std::io::Write;
    writeln!(f, "{key}")?;
    f.flush()?;
    Ok(f)
}

fn check_hostname(raw: &str) -> Result<String, String> {
    let h = raw.trim();
    let ok = h.is_empty()
        || (h.len() <= 63
            && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !h.starts_with('-')
            && !h.ends_with('-'));
    if ok {
        Ok(h.to_string())
    } else {
        Err("The name on the tailnet takes letters, digits and hyphens (no dots or spaces), 63 characters at most.".into())
    }
}

fn check_auth_key(raw: &str) -> Result<Option<String>, String> {
    let k = raw.trim();
    if k.is_empty() {
        return Ok(None);
    }
    if k.len() < 16 || k.len() > 512 || !k.chars().all(|c| c.is_ascii_graphic()) {
        return Err("That does not look like an auth key (tskey-auth-..., one line, no spaces).".into());
    }
    Ok(Some(k.to_string()))
}

pub async fn settings(Json(mut o): Json<Options>) -> AgentResult<Json<Steps>> {
    o.hostname = check_hostname(&o.hostname).map_err(AgentError::Invalid)?;
    let state = read_status().await.and_then(|v| text(&v["BackendState"]));
    if !matches!(state.as_deref(), Some("Running" | "Starting" | "Stopped" | "NeedsMachineAuth")) {
        return Err(AgentError::Conflict("log this server in to Tailscale first".into()));
    }
    let mut steps = Vec::new();
    if o.exit_node {
        ensure_forwarding(&mut steps).await?;
    }
    let mut args = vec!["set".to_string()];
    args.extend(option_flags(&o, true));
    run_cli(&args, &mut steps).await?;
    if !o.exit_node {
        release_forwarding(&mut steps).await;
    }
    Ok(Json(Steps { steps }))
}

pub async fn connect() -> AgentResult<Json<Steps>> {
    let mut steps = Vec::new();
    ensure_daemon(&mut steps).await?;
    match read_status().await.and_then(|v| text(&v["BackendState"])).as_deref() {
        Some("Stopped") => run_cli(&["up".to_string()], &mut steps).await?,
        Some("Running" | "Starting") => steps.push("Already connected.".into()),
        _ => steps.push("tailscaled is running. Log in to connect.".into()),
    }
    Ok(Json(Steps { steps }))
}

pub async fn disconnect() -> AgentResult<Json<Steps>> {
    let mut steps = Vec::new();
    run_cli(&["down".to_string()], &mut steps).await?;
    Ok(Json(Steps { steps }))
}

pub async fn logout() -> AgentResult<Json<Steps>> {
    let mut steps = Vec::new();
    if cancel_login().await {
        steps.push("Stopped the login that was waiting.".into());
    }
    run_cli(&["logout".to_string()], &mut steps).await?;
    remove_forwarding(Path::new(FORWARDING_CONF), &mut steps).await;
    if read_status().await.and_then(|v| text(&v["AuthURL"])).is_some() {
        let unit = daemon_unit().await;
        steps.push(format!("$ systemctl restart {unit} (the unused login link stops working)"));
        exec::run("systemctl", ["restart", unit]).await?;
    }
    Ok(Json(Steps { steps }))
}

async fn ensure_daemon(steps: &mut Vec<String>) -> AgentResult<()> {
    if read_status().await.is_some() {
        return Ok(());
    }
    let unit = daemon_unit().await;
    steps.push(format!("$ systemctl enable --now {unit}"));
    exec::run("systemctl", ["enable", "--now", unit]).await?;
    for _ in 0..20 {
        if read_status().await.is_some() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(AgentError::Conflict(
        "tailscaled started but does not answer; see its log under Logs".into(),
    ))
}

async fn ensure_forwarding(steps: &mut Vec<String>) -> AgentResult<()> {
    if fs::read_to_string(FORWARDING_CONF).await.ok().as_deref() != Some(FORWARDING) {
        fs_atomic::write(Path::new(FORWARDING_CONF), FORWARDING.as_bytes(), 0o644).await?;
        steps.push(format!("wrote {FORWARDING_CONF} (IP forwarding, which an exit node needs)"));
    }
    exec::run("sysctl", ["-e", "-p", FORWARDING_CONF]).await?;
    steps.push(format!("$ sysctl -e -p {FORWARDING_CONF}"));
    Ok(())
}

async fn release_forwarding(steps: &mut Vec<String>) {
    if !fs::try_exists(FORWARDING_CONF).await.unwrap_or(false) {
        return;
    }
    let prefs = match tailscale(&["debug", "prefs"], READ_TIMEOUT).await {
        Ok(o) => serde_json::from_str::<Value>(&o.stdout).ok().map(|v| parse_prefs(&v)),
        Err(_) => None,
    };
    let Some(prefs) = prefs else { return };
    if prefs.exit_node || !prefs.advertised_routes.is_empty() {
        return;
    }
    remove_forwarding(Path::new(FORWARDING_CONF), steps).await;
}

async fn remove_forwarding(conf: &Path, steps: &mut Vec<String>) {
    if !fs::try_exists(conf).await.unwrap_or(false) {
        return;
    }
    match fs_atomic::remove_if_exists(conf).await {
        Ok(()) => steps.push(format!(
            "removed {}; IP forwarding stays on until the next reboot",
            conf.display()
        )),
        Err(e) => steps.push(format!("could not remove {}: {e}", conf.display())),
    }
}

async fn run_cli(args: &[String], steps: &mut Vec<String>) -> AgentResult<()> {
    steps.push(format!("$ tailscale {}", args.join(" ")));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = tailscale(&refs, CLI_TIMEOUT).await.map_err(|e| match e.kind() {
        ErrorKind::NotFound => AgentError::Conflict("Tailscale is not installed".into()),
        _ => AgentError::Io(e),
    })?;
    let lines: Vec<String> = format!("{}\n{}", out.stdout, out.stderr)
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect();
    if out.code != 0 {
        let msg = if lines.is_empty() {
            format!("tailscale {} exited with code {}", args[0], out.code)
        } else {
            lines.join("\n")
        };
        return Err(AgentError::Conflict(msg));
    }
    steps.extend(lines);
    Ok(())
}

struct CliOut {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn tailscale(args: &[&str], limit: Duration) -> std::io::Result<CliOut> {
    let bin = cli_path().ok_or_else(|| std::io::Error::new(ErrorKind::NotFound, "Tailscale is not installed"))?;
    let child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| {
            std::io::Error::new(
                ErrorKind::TimedOut,
                format!("`tailscale {}` did not answer within {} s", args.join(" "), limit.as_secs()),
            )
        })??;
    Ok(CliOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

async fn read_status() -> Option<Value> {
    let o = tailscale(&["status", "--json"], READ_TIMEOUT).await.ok()?;
    serde_json::from_str(&o.stdout).ok()
}

pub(crate) async fn installed() -> bool {
    cli_path().is_some() || unit_exists("tailscaled").await
}

fn cli_path() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/snap/bin"].map(PathBuf::from));
    find_executable(&dirs, "tailscale")
}

fn find_executable(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

async fn daemon_unit() -> &'static str {
    for unit in ["tailscaled", "snap.tailscale.tailscaled"] {
        if unit_exists(unit).await {
            return unit;
        }
    }
    "tailscaled"
}

async fn unit_exists(unit: &str) -> bool {
    let run = Command::new("systemctl")
        .args(["status", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(
        tokio::time::timeout(Duration::from_secs(5), run).await,
        Ok(Ok(s)) if (0..=3).contains(&s.code().unwrap_or(-1))
    )
}

async fn is_active(unit: &str) -> String {
    let run = Command::new("systemctl")
        .args(["is-active", unit])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(5), run).await {
        Ok(Ok(o)) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                "unknown".into()
            } else {
                s
            }
        }
        _ => "unknown".into(),
    }
}

fn first_line(stderr: &str, stdout: &str) -> String {
    stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("tailscale status gave no answer")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn apt_release_reads_ubuntu_debian_and_derivatives() {
        let ubuntu = "PRETTY_NAME=\"Ubuntu 24.04.4 LTS\"\nID=ubuntu\nID_LIKE=debian\nVERSION_CODENAME=noble\nUBUNTU_CODENAME=noble\n";
        assert_eq!(apt_release(ubuntu), Some(("ubuntu", "noble".to_string())));
        let debian = "ID=debian\nVERSION_CODENAME=bookworm\n";
        assert_eq!(apt_release(debian), Some(("debian", "bookworm".to_string())));
        let mint = "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_CODENAME=wilma\nUBUNTU_CODENAME=noble\n";
        assert_eq!(apt_release(mint), Some(("ubuntu", "noble".to_string())));
        assert_eq!(apt_release("ID=fedora\nVERSION_CODENAME=\n"), None);
        assert_eq!(apt_release("ID=ubuntu\n"), None);
        assert_eq!(apt_release("ID=ubuntu\nVERSION_CODENAME=noble main\n"), None);
    }

    #[test]
    fn sources_list_matches_tailscales_file() {
        assert_eq!(
            sources_list("ubuntu", "noble"),
            "# Tailscale packages for ubuntu noble\n\
             deb [signed-by=/usr/share/keyrings/tailscale-archive-keyring.gpg] https://pkgs.tailscale.com/stable/ubuntu noble main\n"
        );
    }

    #[test]
    fn pgp_key_check() {
        let mut old = vec![0x99u8, 0x01, 0x0d];
        old.resize(200, 0);
        assert!(looks_like_pgp_key(&old));
        let mut new = vec![0xC6u8, 0x33];
        new.resize(200, 0);
        assert!(looks_like_pgp_key(&new));
        assert!(!looks_like_pgp_key(b"<html><body>404 Not Found</body></html> padding padding padding padding"));
        let mut armored = b"-----BEGIN PGP PUBLIC KEY BLOCK-----".to_vec();
        armored.resize(200, b'a');
        assert!(!looks_like_pgp_key(&armored));
        assert!(!looks_like_pgp_key(&[0x99, 0x01]));
    }

    #[test]
    fn link_is_the_line_after_to_authenticate() {
        let mut w = LinkWatcher::default();
        let out: Vec<Option<String>> = [
            "",
            "To authenticate, visit:",
            "",
            "\thttps://login.tailscale.com/a/1a2b3c4d5e",
            "",
            "To approve your machine, visit (as admin):",
            "",
            "\thttps://login.tailscale.com/admin/machines",
            "Success.",
        ]
        .iter()
        .map(|l| w.feed(l))
        .collect();
        let found: Vec<String> = out.into_iter().flatten().collect();
        assert_eq!(found, vec!["https://login.tailscale.com/a/1a2b3c4d5e".to_string()]);
    }

    #[test]
    fn hostname_and_key_checks() {
        assert_eq!(check_hostname("  "), Ok(String::new()));
        assert_eq!(check_hostname("vps-1"), Ok("vps-1".to_string()));
        assert!(check_hostname("vps.example.com").is_err());
        assert!(check_hostname("-vps").is_err());
        assert!(check_hostname("my server").is_err());
        assert!(check_hostname(&"a".repeat(64)).is_err());
        assert_eq!(check_auth_key(""), Ok(None));
        assert_eq!(
            check_auth_key(" tskey-auth-kAbc123CNTRL-0123456789abcdef \n"),
            Ok(Some("tskey-auth-kAbc123CNTRL-0123456789abcdef".to_string()))
        );
        assert!(check_auth_key("tskey-auth-k1 tskey-auth-k2-xxxxxxxxxx").is_err());
        assert!(check_auth_key("short").is_err());
    }

    #[test]
    fn up_and_set_arguments() {
        let o = Options {
            hostname: String::new(),
            ssh: true,
            accept_routes: false,
            accept_dns: false,
            exit_node: true,
        };
        assert_eq!(
            up_args(&o, Some(Path::new("/run/vps-panel/tailscale-authkey-x")), false),
            vec![
                "up",
                "--reset",
                "--timeout=900s",
                "--ssh=true",
                "--accept-routes=false",
                "--accept-dns=false",
                "--advertise-exit-node=true",
                "--auth-key=file:/run/vps-panel/tailscale-authkey-x",
            ]
        );
        let named = Options { hostname: "vps-1".into(), ..o.clone() };
        let a = up_args(&named, None, true);
        assert!(a.contains(&"--hostname=vps-1".to_string()));
        assert!(a.contains(&"--force-reauth".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("--auth-key")));
        assert_eq!(option_flags(&o, true)[0], "--hostname=");
    }

    #[test]
    fn status_json_becomes_the_dialog_shape() {
        let v = json!({
            "Version": "1.90.6-t1234567-gabcdef",
            "BackendState": "Running",
            "AuthURL": "",
            "Self": {
                "HostName": "vps-1", "DNSName": "vps-1.tail1234.ts.net.", "OS": "linux",
                "UserID": 12345, "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1"],
                "Online": true, "LastSeen": "0001-01-01T00:00:00Z"
            },
            "Health": [],
            "CurrentTailnet": {"Name": "adrian@example.com", "MagicDNSSuffix": "tail1234.ts.net", "MagicDNSEnabled": true},
            "User": {"12345": {"ID": 12345, "LoginName": "adrian@example.com", "DisplayName": "Adrian"}},
            "Peer": {
                "nodekey:bb": {"HostName": "phone", "DNSName": "phone.tail1234.ts.net.", "OS": "iOS",
                    "TailscaleIPs": ["100.64.0.3"], "Online": false, "LastSeen": "2026-09-20T10:00:00Z",
                    "ExitNode": false, "ExitNodeOption": false},
                "nodekey:aa": {"HostName": "Laptop", "DNSName": "laptop.tail1234.ts.net.", "OS": "windows",
                    "TailscaleIPs": ["100.64.0.2"], "Online": true, "LastSeen": "2026-09-29T10:00:00Z",
                    "ExitNode": false, "ExitNodeOption": true}
            }
        });
        let mut s = TailscaleStatus::default();
        apply_status(&v, &mut s);
        assert_eq!(s.backend_state.as_deref(), Some("Running"));
        assert_eq!(s.version.as_deref(), Some("1.90.6"));
        assert_eq!(s.auth_url, None);
        assert_eq!(s.user.as_deref(), Some("adrian@example.com"));
        assert_eq!(s.tailnet.as_deref(), Some("adrian@example.com"));
        let me = s.node.unwrap();
        assert_eq!(me.dns_name, "vps-1.tail1234.ts.net");
        assert_eq!(me.ips[0], "100.101.102.103");
        assert_eq!(me.last_seen, None);
        let names: Vec<&str> = s.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Laptop", "phone"]);
        assert_eq!(s.peers[0].last_seen, None);
        assert_eq!(s.peers[1].last_seen.as_deref(), Some("2026-09-20T10:00:00Z"));
        assert!(s.peers[0].exit_node_option);
    }

    #[test]
    fn logged_out_status_has_a_link_and_no_node() {
        let v = json!({
            "Version": "1.90.6-t1234567-gabcdef",
            "BackendState": "NeedsLogin",
            "AuthURL": "https://login.tailscale.com/a/abc123",
            "Self": {"HostName": "vps-1", "DNSName": "", "OS": "linux", "UserID": 0,
                     "TailscaleIPs": null, "Online": false, "LastSeen": "0001-01-01T00:00:00Z"},
            "Health": ["You are logged out."],
            "CurrentTailnet": null, "Peer": null, "User": null
        });
        let mut s = TailscaleStatus::default();
        apply_status(&v, &mut s);
        assert_eq!(s.auth_url.as_deref(), Some("https://login.tailscale.com/a/abc123"));
        assert!(s.node.is_none());
        assert!(s.user.is_none());
        assert!(s.peers.is_empty());
        assert_eq!(s.health, vec!["You are logged out."]);
    }

    #[test]
    fn prefs_json() {
        let v = json!({
            "Hostname": "edge", "RunSSH": true, "RouteAll": false, "CorpDNS": false,
            "AdvertiseRoutes": ["10.0.0.0/24", "0.0.0.0/0", "::/0"], "ShieldsUp": false
        });
        assert_eq!(
            parse_prefs(&v),
            Prefs {
                hostname: "edge".into(),
                ssh: true,
                accept_routes: false,
                accept_dns: false,
                exit_node: true,
                advertised_routes: vec!["10.0.0.0/24".into()],
                shields_up: false,
            }
        );
        let none = parse_prefs(&json!({"AdvertiseRoutes": null, "CorpDNS": true}));
        assert!(!none.exit_node && none.accept_dns && none.advertised_routes.is_empty());
    }

    #[test]
    fn login_is_refused_once_logged_in() {
        for s in ["Running", "Starting", "Stopped", "NeedsMachineAuth"] {
            assert!(refuse_login_in(s).is_err(), "{s}");
        }
        for s in ["NeedsLogin", "NoState"] {
            assert!(refuse_login_in(s).is_ok(), "{s}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn finds_a_hand_installed_cli_by_its_exec_bit() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (plain, bin) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(plain.join("tailscale"), "not a program").unwrap();
        std::fs::write(bin.join("tailscale"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(bin.join("tailscale"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let dirs = vec![PathBuf::from("/nonexistent"), plain.clone(), bin.clone()];
        assert_eq!(find_executable(&dirs, "tailscale"), Some(bin.join("tailscale")));
        assert_eq!(find_executable(&dirs[..2], "tailscale"), None);
    }

    #[tokio::test]
    async fn the_forwarding_file_goes_once_and_only_when_nobody_is_logged_in() {
        for state in ["NeedsLogin", "Stopped", "NoState"] {
            assert!(!super::is_logged_in(Some(state)), "{state}");
        }
        assert!(!super::is_logged_in(None));
        assert!(super::is_logged_in(Some("Running")) && super::is_logged_in(Some("NeedsMachineAuth")));

        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("99-forwarding.conf");
        std::fs::write(&conf, FORWARDING).unwrap();
        let mut steps = Vec::new();
        super::remove_forwarding(&conf, &mut steps).await;
        super::remove_forwarding(&conf, &mut steps).await;
        assert!(!conf.exists());
        assert_eq!(steps.len(), 1);
    }

    fn tracker() -> (tempfile::TempDir, TaskTracker) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::PanelDb::open(&dir.path().join("panel.db")).unwrap();
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE tasks (id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL,
                 started_at TEXT NOT NULL, finished_at TEXT, log_blob TEXT NOT NULL DEFAULT '');",
            )
        })
        .unwrap();
        (dir, TaskTracker::new(db))
    }

    async fn finished(tasks: &TaskTracker, id: &str) -> crate::ipc::tasks::TaskState {
        use crate::ipc::tasks::TaskStatus;
        for _ in 0..300 {
            let t = tasks.get(id).unwrap();
            if matches!(t.status, TaskStatus::Succeeded | TaskStatus::Failed) {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("task {id} did not finish");
    }

    #[tokio::test]
    #[ignore = "root only: installs Tailscale on this machine (apt) and starts a login without finishing it; purge it afterwards"]
    async fn installs_and_hands_out_a_login_link() {
        use crate::ipc::tasks::TaskStatus;
        let (_dir, tasks) = tracker();

        let task = tasks.create("quick-install:tailscale");
        let id = task.id.clone();
        install(task).await;
        let done = tasks.get(&id).unwrap();
        println!("--- install log\n{}", done.log.join("\n"));
        assert!(matches!(done.status, TaskStatus::Succeeded));
        let os = std::fs::read_to_string("/etc/os-release").unwrap();
        let (distro, codename) = apt_release(&os).unwrap();
        assert_eq!(std::fs::read_to_string(SOURCES_LIST).unwrap(), sources_list(distro, &codename));
        assert!(looks_like_pgp_key(&std::fs::read(KEYRING).unwrap()));

        let st = read_all().await;
        println!(
            "--- after install: state {:?}, version {:?}, daemon {}, error {:?}, prefs {:?}",
            st.backend_state, st.version, st.daemon, st.error, st.prefs
        );
        assert!(st.installed);
        assert!(installed().await, "the quick-install card sees it");
        assert_eq!(st.daemon, "active");
        assert!(st.node.is_none());
        assert!(settings(Json(Options::default())).await.is_err());

        let req = || LoginReq {
            options: Options { hostname: "vps-panel-test".into(), ..Default::default() },
            auth_key: String::new(),
        };
        let first = start_login(&tasks, req()).await.unwrap().task_id;
        let mut url = None;
        for _ in 0..60 {
            let st = read_all().await;
            if st.auth_url.is_some() {
                assert_eq!(st.login_task.as_deref(), Some(first.as_str()));
                url = st.auth_url;
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let url = url.expect("a login link within 30 s");
        println!("--- login link: {url}");
        assert!(url.starts_with("https://login.tailscale.com/"), "{url}");
        let log = tasks.get(&first).unwrap().log;
        println!("--- first login log\n{}", log.join("\n"));
        assert!(log.iter().any(|l| l.trim() == url), "the CLI printed the link");
        let captured = LOGIN.lock().unwrap().as_ref().and_then(|l| l.auth_url.clone());
        assert_eq!(captured.as_deref(), Some(url.as_str()));
        let prefs = read_all().await.prefs.unwrap();
        assert_eq!(prefs.hostname, "vps-panel-test");
        assert!(!prefs.accept_dns && !prefs.ssh && !prefs.exit_node);

        let second = start_login(&tasks, req()).await.unwrap().task_id;
        let old = finished(&tasks, &first).await;
        assert!(matches!(old.status, TaskStatus::Failed));
        assert!(old.log.iter().any(|l| l.contains("another login")), "{:?}", old.log);
        let mut again = None;
        for _ in 0..60 {
            let st = read_all().await;
            if st.login_task.as_deref() == Some(second.as_str()) && st.auth_url.is_some() {
                again = st.auth_url;
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        println!("--- second link: {again:?} (same as the first: {})", again.as_deref() == Some(url.as_str()));
        assert!(again.is_some());

        match logout().await {
            Ok(Json(s)) => println!("--- logout: {:?}", s.steps),
            Err(e) => println!("--- logout error: {e}"),
        }
        let stopped = finished(&tasks, &second).await;
        assert!(matches!(stopped.status, TaskStatus::Failed));
        assert!(LOGIN.lock().unwrap().is_none());
        let st = read_all().await;
        println!("--- after logout: state {:?}, link {:?}", st.backend_state, st.auth_url);
        assert!(st.auth_url.is_none());
        let raw = read_status().await.unwrap();
        assert_eq!(text(&raw["AuthURL"]), None, "{raw}");
        assert!(!st.server_hostname.is_empty());

        match connect().await {
            Ok(Json(s)) => println!("--- connect while logged out: {:?}", s.steps),
            Err(e) => println!("--- connect error: {e}"),
        }

        let mut steps = Vec::new();
        ensure_forwarding(&mut steps).await.unwrap();
        assert_eq!(std::fs::read_to_string(FORWARDING_CONF).unwrap(), FORWARDING);
        release_forwarding(&mut steps).await;
        println!("--- forwarding: {steps:?}");
        assert!(!Path::new(FORWARDING_CONF).exists());
    }
}
