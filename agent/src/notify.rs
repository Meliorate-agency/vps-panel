use crate::db::PanelDb;
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::OkResponse;
use crate::state::AppState;
use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

pub mod agent_channel;

static HOST: OnceLock<String> = OnceLock::new();

pub fn init(panel_host: &str) {
    let _ = HOST.set(panel_host.to_string());
}

const ENV_PATH: &str = "/etc/vps-panel/.env";

fn env_value(env: &str, key: &str) -> Option<String> {
    env.lines()
        .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|v| !v.is_empty())
}

fn host_and_base(env: &str, started_with: Option<&str>) -> (String, String) {
    let host = env_value(env, "PANEL_HOST")
        .map(|h| h.to_lowercase())
        .or_else(|| started_with.map(str::trim).filter(|h| !h.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "vps-panel".to_string());
    let scheme = if env_value(env, "COOKIE_SECURE").as_deref() == Some("1") || env.is_empty() {
        "https"
    } else {
        "http"
    };
    let base = format!("{scheme}://{host}");
    (host, base)
}

fn host_now() -> (String, String) {
    let env = std::fs::read_to_string(ENV_PATH).unwrap_or_default();
    host_and_base(&env, HOST.get().map(String::as_str))
}

fn host() -> String {
    host_now().0
}

pub const EVENTS: &[&str] = &[
    "ssl.fail",
    "backup.fail",
    "deploy.fail",
    "task.fail",
    "service.fail",
    "service.ok",
    "disk.full",
    "disk.ok",
    "mail.fail",
    "mail.ok",
    "memory.oom",
    "network.peer_down",
    "network.peer_up",
    "network.transfer_request",
];

pub fn event_for_task(kind: &str) -> &'static str {
    if kind.starts_with("ssl.") || kind.starts_with("sites.ssl") || kind.starts_with("mail.ssl") {
        "ssl.fail"
    } else if kind.starts_with("backups.") {
        "backup.fail"
    } else if kind.starts_with("apps.") {
        "deploy.fail"
    } else {
        "task.fail"
    }
}

fn describe_task(kind: &str) -> String {
    let (head, arg) = match kind.split_once(':') {
        Some((h, a)) => (h, a),
        None => (kind, ""),
    };
    match (head, arg) {
        ("ssl.issue", d) => format!("Certificate order for {d}"),
        ("ssl.renew", d) => format!("Certificate renewal for {d}"),
        ("sites.ssl", d) => format!("Certificate for {d}"),
        ("mail.ssl", d) => format!("Mail certificate for mail.{d}"),
        ("backups.run", "auto") => "Automatic backup".to_string(),
        ("backups.run", _) => "Backup".to_string(),
        ("backups.restore", s) => format!("Restore of snapshot {s}"),
        ("apps.create", a) => format!("Deploy of the app {a}"),
        ("apps.update", a) => format!("Update of the app {a}"),
        ("apps.command", a) => format!("Command in the app {a}"),
        ("apps.update-all", _) => "Update all apps".to_string(),
        ("apps.recover", a) => format!("Putting back the last build of the app {a}"),
        ("system", "self-update") => "Panel update".to_string(),
        ("system", "apt-upgrade") => "System package upgrade".to_string(),
        ("db", rest) if rest.starts_with("import:") => {
            format!("Database import into {}", &rest["import:".len()..])
        }
        ("quick-install", a) => format!("Install of {a}"),
        _ => format!("The task {kind}"),
    }
}

fn reported(kind: &str) -> bool {
    kind != "tailscale:up" && kind != crate::handlers::app_update_queue::QUEUE_TASK_KIND
}

fn retried_daily(kind: &str) -> bool {
    kind.starts_with("ssl.renew:") || kind.starts_with("mail.ssl:")
}

fn reported_once(kind: &str) -> bool {
    retried_daily(kind) || kind == crate::handlers::backups::AUTO_KIND
}

#[derive(Clone, Debug)]
pub struct Message {
    pub event: &'static str,
    pub subject: String,
    pub body: String,
    pub since: DateTime<Utc>,
    pub look: Option<(String, String)>,
    pub detail: Option<(String, String)>,
}

impl Message {
    pub fn new(event: &'static str, subject: impl Into<String>, body: impl Into<String>) -> Self {
        Message {
            event,
            subject: subject.into(),
            body: body.into(),
            since: Utc::now(),
            look: None,
            detail: None,
        }
    }
    pub fn since(mut self, at: DateTime<Utc>) -> Self {
        self.since = at;
        self
    }
    pub fn look(mut self, page: &str, path: impl Into<String>) -> Self {
        self.look = Some((page.to_string(), path.into()));
        self
    }
    pub fn detail(mut self, heading: &str, lines: impl Into<String>) -> Self {
        let lines: String = lines.into();
        if !lines.trim().is_empty() {
            self.detail = Some((heading.to_string(), lines.trim_end().to_string()));
        }
        self
    }
}

fn fmt_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn panel_url(path: &str) -> String {
    format!("{}{path}", host_now().1)
}

fn subject_line(msg: &Message) -> String {
    let s: String = msg.subject.replace(['\r', '\n'], " ").chars().take(200).collect();
    format!("[{}] {s}", host())
}

fn body_head(msg: &Message, with_detail: bool) -> String {
    let mut t = msg.body.trim_end().to_string();
    t.push_str(&format!("\n\nServer: {}\nWhen: {}", host(), fmt_time(msg.since)));
    if let Some((page, path)) = &msg.look {
        t.push_str(&format!("\nIn the panel: {page}, {}", panel_url(path)));
    }
    if msg.detail.is_some() && !with_detail {
        t.push_str("\n\nLog lines are left out on this channel; the panel has them.");
    }
    t
}

fn render_text(msg: &Message, with_detail: bool) -> String {
    let head = body_head(msg, with_detail);
    match (&msg.detail, with_detail) {
        (Some((heading, lines)), true) => format!("{head}\n\n{heading}:\n{lines}"),
        _ => head,
    }
}

fn fit(head: &str, detail: Option<&(String, String)>, max: usize, measure: fn(&str) -> usize) -> String {
    if let Some((heading, lines)) = detail {
        let full = format!("{head}\n\n{heading}:\n{lines}");
        if measure(&full) <= max {
            return full;
        }
        let prefix = format!("{head}\n\n{heading} (the last ones):\n");
        if measure(&prefix) < max {
            let budget = max - measure(&prefix);
            let mut used = 0;
            let mut kept: Vec<&str> = Vec::new();
            for line in lines.lines().rev() {
                let cost = measure(line) + 1;
                if used + cost > budget {
                    break;
                }
                used += cost;
                kept.push(line);
            }
            if kept.is_empty() {
                let last = lines.lines().last().unwrap_or("");
                return format!("{prefix}{}", cut_end(last, budget, measure));
            }
            kept.reverse();
            return format!("{prefix}{}", kept.join("\n"));
        }
    }
    cut_end(head, max, measure)
}

fn cut_end(s: &str, max: usize, measure: fn(&str) -> usize) -> String {
    const MARK: &str = " [...]";
    if measure(s) <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(measure(MARK));
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let mut buf = [0u8; 4];
        let n = measure(c.encode_utf8(&mut buf));
        if used + n > room {
            break;
        }
        used += n;
        out.push(c);
    }
    out.push_str(MARK);
    out
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn byte_len(s: &str) -> usize {
    s.len()
}

const TELEGRAM_MAX: usize = 4000;

fn telegram_text(msg: &Message, with_detail: bool) -> String {
    let head = format!("{}\n\n{}", subject_line(msg), body_head(msg, with_detail));
    let detail = if with_detail { msg.detail.as_ref() } else { None };
    fit(&head, detail, TELEGRAM_MAX, utf16_len)
}

const WEBHOOK_TEXT_MAX: usize = 1900;

fn webhook_payload(msg: &Message, with_detail: bool) -> serde_json::Value {
    let head = format!("{}\n{}", subject_line(msg), body_head(msg, with_detail));
    let detail = if with_detail { msg.detail.as_ref() } else { None };
    let text = fit(&head, detail, WEBHOOK_TEXT_MAX, byte_len);
    serde_json::json!({
        "event": msg.event,
        "host": host(),
        "subject": subject_line(msg),
        "message": render_text(msg, with_detail),
        "since": msg.since.to_rfc3339(),
        "link": msg.look.as_ref().map(|(_, path)| panel_url(path)),
        "text": text,
        "content": text,
    })
}

fn encode_header(value: &str) -> String {
    use base64::Engine;
    if value.chars().all(|c| (' '..='~').contains(&c)) {
        return value.to_string();
    }
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in value.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut chunk));
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        words.push(chunk);
    }
    words
        .iter()
        .map(|w| format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(w)))
        .collect::<Vec<_>>()
        .join("\n ")
}

const EMAIL_LINE_MAX: usize = 900;

fn email_text(msg: &Message, from: Option<&str>, to: &str) -> String {
    let mut out = String::new();
    if let Some(f) = from {
        out.push_str(&format!("From: \"{}\" <{f}>\n", host()));
    }
    out.push_str(&format!("To: {to}\n"));
    out.push_str(&format!("Subject: {}\n", encode_header(&subject_line(msg))));
    out.push_str("MIME-Version: 1.0\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n");
    out.push_str("Auto-Submitted: auto-generated\n");
    out.push_str(&format!("X-Panel-Event: {}\n\n", msg.event));
    for line in render_text(msg, true).lines() {
        out.push_str(&cut_end(line, EMAIL_LINE_MAX, byte_len));
        out.push('\n');
    }
    out
}

#[derive(Clone, Debug)]
struct Channel {
    id: Option<i64>,
    channel: String,
    target: String,
    events: String,
    secret: Option<String>,
    log_lines: bool,
}

impl Channel {
    fn with_detail(&self) -> bool {
        self.channel == "email" || self.log_lines
    }
}

fn subscribes(events: &str, event: &str) -> bool {
    let mut list = events.split(',').map(str::trim).filter(|e| !e.is_empty()).peekable();
    list.peek().is_none() || list.any(|e| e == event)
}

fn read_channels(conn: &Connection, id: Option<i64>) -> rusqlite::Result<Vec<Channel>> {
    let row = |r: &rusqlite::Row<'_>| {
        Ok(Channel {
            id: Some(r.get(0)?),
            channel: r.get(1)?,
            target: r.get(2)?,
            events: r.get(3)?,
            secret: r.get(4)?,
            log_lines: r.get::<_, Option<i64>>(5)?.unwrap_or(1) != 0,
        })
    };
    let filter = if id.is_some() { " WHERE id = ?1" } else { "" };
    let with = format!("SELECT id, channel, target, events, secret, log_lines FROM notifications{filter}");
    let without = format!("SELECT id, channel, target, events, secret, 1 FROM notifications{filter}");
    let mut stmt = match conn.prepare(&with) {
        Ok(s) => s,
        Err(_) => conn.prepare(&without)?,
    };
    let rows = match id {
        Some(id) => stmt.query_map([id], row)?.collect(),
        None => stmt.query_map([], row)?.collect(),
    };
    rows
}

fn is_plain_address(a: &str) -> bool {
    a.contains('@') && !a.contains([',', ' ', '<', '>', '"', '\r', '\n'])
}

fn email_from(db: &PanelDb) -> Option<String> {
    db.with(|conn| {
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'notifications.email_from'",
            [],
            |r| r.get::<_, String>(0),
        )
    })
    .ok()
    .map(|v| v.trim().to_string())
    .filter(|v| is_plain_address(v))
}

fn is_bot_token(t: &str) -> bool {
    t.split_once(':').is_some_and(|(id, key)| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && key.len() >= 20
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn is_chat_id(t: &str) -> bool {
    let digits = t.strip_prefix('-').unwrap_or(t);
    (1..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn check_channel(ch: &Channel) -> Result<(), String> {
    let target = ch.target.trim();
    if target.is_empty() || target.contains(['\r', '\n']) {
        return Err("invalid notification target".into());
    }
    match ch.channel.as_str() {
        "email" if !is_plain_address(target) => Err(format!("not an email address: {target}")),
        "email" => Ok(()),
        "telegram" => {
            if !is_bot_token(ch.secret.as_deref().unwrap_or("").trim()) {
                Err("missing or malformed Telegram bot token".into())
            } else if !is_chat_id(target) {
                Err(format!("not a Telegram user ID: {target}"))
            } else {
                Ok(())
            }
        }
        "webhook" => {
            if !(target.starts_with("https://") || target.starts_with("http://")) {
                Err(format!("not an http(s) URL: {target}"))
            } else if target.chars().any(|c| c.is_control()) {
                Err("the webhook URL must not contain line breaks or control characters".into())
            } else {
                Ok(())
            }
        }
        agent_channel::CHANNEL => agent_channel::check(ch),
        other => Err(format!("unknown channel {other}")),
    }
}

#[derive(Debug, PartialEq)]
struct Fail {
    why: String,
    retry: Option<Duration>,
}

impl Fail {
    fn permanent(why: impl Into<String>) -> Self {
        Fail { why: why.into(), retry: None }
    }
    fn transient(why: impl Into<String>) -> Self {
        Fail { why: why.into(), retry: Some(Duration::ZERO) }
    }
}

type Attempt = Result<Option<String>, Fail>;

const RETRY_DELAYS: &[Duration] = &[Duration::from_secs(30), Duration::from_secs(300)];
const RETRY_MAX: Duration = Duration::from_secs(600);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);

fn curl_transient(code: i32) -> bool {
    matches!(code, 5 | 6 | 7 | 28 | 35 | 52 | 55 | 56)
}

fn exec_fail(e: AgentError) -> Fail {
    match e {
        AgentError::Subprocess { cmd, code, stderr } => {
            let why = format!("{cmd}: {}", stderr.trim());
            if cmd == "curl" && !curl_transient(code) {
                Fail::permanent(why)
            } else {
                Fail::transient(why)
            }
        }
        other => Fail::transient(other.to_string()),
    }
}

async fn attempt(ch: &Channel, from: Option<&str>, msg: &Message) -> Attempt {
    check_channel(ch).map_err(Fail::permanent)?;
    let run = async {
        match ch.channel.as_str() {
            "email" => send_email(ch.target.trim(), from, msg).await,
            "telegram" => send_telegram(ch, msg).await,
            agent_channel::CHANNEL => agent_channel::send_test(ch, msg).await,
            _ => send_webhook(ch, msg).await,
        }
    };
    match tokio::time::timeout(ATTEMPT_TIMEOUT, run).await {
        Ok(r) => r,
        Err(_) => Err(Fail::transient(format!("no answer within {} s", ATTEMPT_TIMEOUT.as_secs()))),
    }
}

async fn send_email(to: &str, from: Option<&str>, msg: &Message) -> Attempt {
    let text = email_text(msg, from, to);
    let mut args = vec!["-t", "-oi"];
    if let Some(f) = from {
        args.extend(["-f", f]);
    }
    exec::run_with_input("sendmail", args, &text).await.map_err(exec_fail)?;
    if exec::run("postfix", ["status"]).await.is_err() {
        return Ok(Some(
            "handed to Postfix, which is not running: it goes out once Postfix runs again".into(),
        ));
    }
    Ok(None)
}

async fn send_telegram(ch: &Channel, msg: &Message) -> Attempt {
    let token = ch.secret.as_deref().unwrap_or("").trim();
    let payload = serde_json::json!({
        "chat_id": ch.target.trim(),
        "text": telegram_text(msg, ch.with_detail()),
        "disable_web_page_preview": true,
    });
    let config = format!(
        "url = \"https://api.telegram.org/bot{token}/sendMessage\"\n\
         header = \"Content-Type: application/json\"\n\
         data-binary = \"{}\"\n",
        curl_quote(&payload.to_string())
    );
    let out = exec::run_with_input("curl", ["-sS", "-m", "15", "-K", "-"], &config)
        .await
        .map_err(exec_fail)?;
    telegram_answer(&out.stdout)
}

fn telegram_answer(body: &str) -> Attempt {
    let resp: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    if resp["ok"] == true {
        return Ok(None);
    }
    let why = format!(
        "Telegram: {}",
        resp["description"].as_str().unwrap_or("no answer from api.telegram.org")
    );
    let code = resp["error_code"].as_i64().unwrap_or(0);
    if code == 429 {
        let after = resp["parameters"]["retry_after"].as_u64().unwrap_or(30);
        return Err(Fail { why, retry: Some(Duration::from_secs(after)) });
    }
    if code >= 500 || code == 0 {
        return Err(Fail::transient(why));
    }
    Err(Fail::permanent(why))
}

async fn send_webhook(ch: &Channel, msg: &Message) -> Attempt {
    let payload = webhook_payload(msg, ch.with_detail());
    let url_file = curl_url_file(ch.target.trim()).map_err(|e| Fail::transient(e.to_string()))?;
    let url_config = url_file.path().to_string_lossy().into_owned();
    let out = exec::run_with_input(
        "curl",
        [
            "-sS", "-g", "-m", "15", "-X", "POST",
            "-H", "Content-Type: application/json",
            "--data-binary", "@-", "-K", url_config.as_str(),
            "-w", "\n%{http_code} %{redirect_url}",
        ],
        &payload.to_string(),
    )
    .await
    .map_err(exec_fail)?;
    webhook_answer(&out.stdout)
}

fn webhook_answer(out: &str) -> Attempt {
    let (body, status) = out.rsplit_once('\n').unwrap_or(("", out));
    let mut parts = status.trim().splitn(2, ' ');
    let code: u16 = parts.next().unwrap_or("").parse().unwrap_or(0);
    let location = parts.next().unwrap_or("").trim();
    let said: String = body.trim().chars().take(200).collect();
    let said = if said.is_empty() { String::new() } else { format!(": {said}") };
    match code {
        200..=299 => Ok(None),
        300..=399 => Err(Fail::permanent(format!(
            "the webhook answered {code} (moved{}); save the address it points to",
            if location.is_empty() { String::new() } else { format!(" to {location}") }
        ))),
        429 | 500..=599 => Err(Fail::transient(format!("the webhook answered {code}{said}"))),
        0 => Err(Fail::transient("no answer from the webhook".to_string())),
        _ => Err(Fail::permanent(format!("the webhook refused the message ({code}){said}"))),
    }
}

fn curl_quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn curl_url_file(url: &str) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let dir = std::path::Path::new("/run/vps-panel");
    let mut b = tempfile::Builder::new();
    b.prefix("notify-url-");
    let mut f = if dir.is_dir() { b.tempfile_in(dir)? } else { b.tempfile()? };
    writeln!(f, "url = \"{}\"", curl_quote(url))?;
    f.flush()?;
    Ok(f)
}

fn next_wait(tried: usize, fail: &Fail, delays: &[Duration]) -> Option<Duration> {
    let asked = fail.retry?;
    let ours = *delays.get(tried.checked_sub(1)?)?;
    Some(ours.max(asked.min(RETRY_MAX)))
}

async fn deliver(ch: &Channel, from: Option<&str>, msg: &Message, delays: &[Duration]) -> Result<Option<String>, String> {
    let mut tried = 0;
    loop {
        tried += 1;
        match attempt(ch, from, msg).await {
            Ok(note) => return Ok(note),
            Err(fail) => match next_wait(tried, &fail, delays) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => {
                    let tries = if tried > 1 { format!(" (after {tried} tries)") } else { String::new() };
                    return Err(format!("{}{tries}", fail.why));
                }
            },
        }
    }
}

fn record(conn: &Connection, id: i64, event: &str, result: &Result<Option<String>, String>) {
    let (ok, detail) = match result {
        Ok(note) => (1, note.clone()),
        Err(why) => (0, Some(why.clone())),
    };
    let _ = conn.execute(
        "UPDATE notifications SET last_at = ?1, last_event = ?2, last_ok = ?3, last_detail = ?4 WHERE id = ?5",
        params![Utc::now().to_rfc3339(), event, ok, detail, id],
    );
}

pub fn notify(db: &PanelDb, msg: Message) {
    send(db, None, msg);
}

fn report(db: &PanelDb, key: &str, msg: Message) {
    send(db, Some(key.to_string()), msg);
}

fn send(db: &PanelDb, key: Option<String>, msg: Message) {
    debug_assert!(EVENTS.contains(&msg.event), "{} is not in EVENTS", msg.event);
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let db = db.clone();
    let key = key.map(|key| {
        let before = db.with(|conn| start_sending(conn, &key)).unwrap_or(0);
        (key, before)
    });
    rt.spawn(async move {
        let channels: Vec<Channel> = db
            .with(|conn| read_channels(conn, None))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| subscribes(&c.events, msg.event))
            .collect();
        let nobody = channels.is_empty();
        let from = email_from(&db);
        let mut sending = tokio::task::JoinSet::new();
        for ch in channels {
            let (db, msg, from, key) = (db.clone(), msg.clone(), from.clone(), key.clone());
            sending.spawn(async move {
                if let (agent_channel::CHANNEL, Some(id)) = (ch.channel.as_str(), ch.id) {
                    let waits = agent_channel::enqueue(&db, id, &msg, ch.with_detail());
                    if let (Ok(()), Some((key, _))) = (&waits, &key) {
                        let _ = db.with(|conn| sent(conn, key));
                    }
                    return waits.is_ok();
                }
                let result = deliver(&ch, from.as_deref(), &msg, RETRY_DELAYS).await;
                if let Err(e) = &result {
                    tracing::warn!(channel = %ch.channel, event = msg.event, error = %e, "notification not delivered");
                }
                let _ = db.with(|conn| {
                    if let Some(id) = ch.id {
                        record(conn, id, msg.event, &result);
                    }
                    match &key {
                        Some((key, _)) if result.is_ok() => sent(conn, key),
                        _ => Ok(()),
                    }
                });
                result.is_ok()
            });
        }
        let mut delivered = false;
        while let Some(done) = sending.join_next().await {
            delivered |= done.unwrap_or(false);
        }
        if let (false, Some((key, before))) = (delivered, key) {
            let _ = db.with(|conn| not_sent(conn, &key, if nobody { None } else { Some(before + 1) }, Utc::now()));
        }
    });
}

const SENDING: &str = "sending:";
const AGAIN: &str = "again:";
const AGAIN_AFTER_MINUTES: &[i64] = &[5, 15, 60, 360, 1440];

fn tries(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.strip_prefix(AGAIN).or_else(|| v.strip_prefix(SENDING)))
        .and_then(|v| v.split(':').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn may_report(value: Option<&str>, now: DateTime<Utc>) -> bool {
    match value.and_then(|v| v.strip_prefix(AGAIN)).and_then(|v| v.split_once(':')) {
        Some((_, at)) => parse_time(at) <= now,
        None => true,
    }
}

fn start_sending(conn: &Connection, key: &str) -> rusqlite::Result<usize> {
    let value: Option<Option<String>> =
        conn.query_row("SELECT value FROM notify_state WHERE key = ?1", [key], |r| r.get(0)).optional()?;
    let before = tries(value.flatten().as_deref());
    conn.execute(
        "UPDATE notify_state SET value = ?1 WHERE key = ?2 AND reported = 1",
        params![format!("{SENDING}{before}"), key],
    )?;
    Ok(before)
}

fn sent(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE notify_state SET value = NULL WHERE key = ?1 AND reported = 1 AND value LIKE 'sending:%'",
        [key],
    )
    .map(|_| ())
}

fn not_sent(conn: &Connection, key: &str, tried: Option<usize>, now: DateTime<Utc>) -> rusqlite::Result<()> {
    let value = tried.map(|n| {
        let minutes = AGAIN_AFTER_MINUTES[n.clamp(1, AGAIN_AFTER_MINUTES.len()) - 1];
        format!("{AGAIN}{n}:{}", (now + chrono::Duration::minutes(minutes)).to_rfc3339())
    });
    conn.execute(
        "UPDATE notify_state SET reported = 0, value = ?1 WHERE key = ?2 AND reported = 1 AND value LIKE 'sending:%'",
        params![value, key],
    )
    .map(|_| ())
}

pub fn ensure_schema(db: &PanelDb) -> AgentResult<()> {
    db.with(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS notify_state (
                key       TEXT PRIMARY KEY,
                since     TEXT NOT NULL,
                seen      INTEGER NOT NULL DEFAULT 1,
                reported  INTEGER NOT NULL DEFAULT 0,
                value     TEXT
            );
            UPDATE notify_state SET reported = 0, value = NULL WHERE reported = 1 AND value LIKE 'sending:%';",
        )?;
        conn.execute_batch(agent_channel::SCHEMA)
    })
}

fn parse_time(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).unwrap_or_else(|_| Utc::now())
}

fn mark_once(conn: &Connection, key: &str, now: DateTime<Utc>) -> rusqlite::Result<bool> {
    let known: Option<(i64, Option<String>)> = conn
        .query_row("SELECT reported, value FROM notify_state WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match known {
        None => {
            conn.execute(
                "INSERT INTO notify_state (key, since, reported) VALUES (?1, ?2, 1)",
                params![key, now.to_rfc3339()],
            )?;
            Ok(true)
        }
        Some((0, value)) if may_report(value.as_deref(), now) => {
            conn.execute("UPDATE notify_state SET reported = 1 WHERE key = ?1", [key])?;
            Ok(true)
        }
        Some(_) => Ok(false),
    }
}

fn unmark(conn: &Connection, key: &str) -> rusqlite::Result<Option<DateTime<Utc>>> {
    let since: Option<String> = conn
        .query_row("SELECT since FROM notify_state WHERE key = ?1", [key], |r| r.get(0))
        .optional()?;
    conn.execute("DELETE FROM notify_state WHERE key = ?1", [key])?;
    Ok(since.map(|s| parse_time(&s)))
}

#[derive(Debug, Clone)]
struct Seen {
    key: String,
    raise: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Changes {
    raised: Vec<(String, DateTime<Utc>)>,
    cleared: Vec<(String, DateTime<Utc>)>,
}

fn reconcile(
    conn: &Connection,
    family: &str,
    seen: &[Seen],
    debounce: i64,
    now: DateTime<Utc>,
) -> rusqlite::Result<Changes> {
    let first_look = conn.execute(
        "INSERT OR IGNORE INTO notify_state (key, since, reported) VALUES (?1, ?2, 2)",
        params![format!("baseline:{family}"), now.to_rfc3339()],
    )? == 1;
    let mut known: HashMap<String, (String, i64, i64, Option<String>)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT key, since, seen, reported, value FROM notify_state WHERE substr(key, 1, ?1) = ?2",
        )?;
        let rows = stmt.query_map(params![family.len() as i64, family], |r| {
            Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        })?;
        for row in rows {
            let (k, v) = row?;
            known.insert(k, v);
        }
    }
    let mut changes = Changes::default();
    let mut done: HashSet<&str> = HashSet::new();
    for s in seen {
        if !s.key.starts_with(family) || !done.insert(s.key.as_str()) {
            continue;
        }
        match known.remove(&s.key) {
            Some((since, n, reported, value)) => {
                let n = n + 1;
                let raise = reported == 0 && s.raise && n >= debounce && may_report(value.as_deref(), now);
                conn.execute(
                    "UPDATE notify_state SET seen = ?1, reported = ?2 WHERE key = ?3",
                    params![n, if raise { 1 } else { reported }, s.key],
                )?;
                if raise {
                    changes.raised.push((s.key.clone(), parse_time(&since)));
                }
            }
            None if s.raise => {
                let reported = if first_look {
                    2
                } else if debounce <= 1 {
                    1
                } else {
                    0
                };
                conn.execute(
                    "INSERT INTO notify_state (key, since, seen, reported) VALUES (?1, ?2, 1, ?3)",
                    params![s.key, now.to_rfc3339(), reported],
                )?;
                if reported == 1 {
                    changes.raised.push((s.key.clone(), now));
                }
            }
            None => {}
        }
    }
    for (key, (since, _, reported, value)) in known {
        conn.execute("DELETE FROM notify_state WHERE key = ?1", [&key])?;
        if reported == 1 && !value.is_some_and(|v| v.starts_with(SENDING)) {
            changes.cleared.push((key, parse_time(&since)));
        }
    }
    changes.raised.sort();
    changes.cleared.sort();
    Ok(changes)
}

fn reconcile_db(db: &PanelDb, family: &str, seen: &[Seen], debounce: i64) -> Option<Changes> {
    match db.with(|conn| reconcile(conn, family, seen, debounce, Utc::now())) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(family, error = %e, "notification state not readable");
            None
        }
    }
}

pub fn problem(db: &PanelDb, key: &str, msg: Message) {
    let key = format!("problem:{key}");
    if let Ok(true) = db.with(|conn| mark_once(conn, &key, Utc::now())) {
        report(db, &key, msg);
    }
}

pub fn resolved(db: &PanelDb, key: &str) {
    let _ = db.with(|conn| unmark(conn, &format!("problem:{key}")));
}

fn task_message(kind: &str, id: &str, log_tail: &str) -> Message {
    let what = describe_task(kind);
    let mut body = format!("{what} failed on {}.", host());
    if retried_daily(kind) {
        body.push_str(
            " The panel tries again every day; you hear about it again once it has worked \
             and fails anew, or when the certificate is close to expiry.",
        );
    } else if reported_once(kind) {
        body.push_str(
            " The Backups page says why and when the next one runs. You hear about this again once a \
             backup has worked and one fails anew.",
        );
    }
    Message::new(event_for_task(kind), format!("{what} failed"), body)
        .look("Tasks", format!("/tasks/{id}"))
        .detail("Last log lines", log_tail)
}

pub fn task_failed(db: &PanelDb, kind: &str, id: &str, log_tail: &str) {
    if !reported(kind) {
        return;
    }
    if reported_once(kind) {
        match db.with(|conn| mark_once(conn, &format!("task:{kind}"), Utc::now())) {
            Ok(false) => return,
            Ok(true) | Err(_) => {}
        }
        report(db, &format!("task:{kind}"), task_message(kind, id, log_tail));
        return;
    }
    notify(db, task_message(kind, id, log_tail));
}

pub fn task_succeeded(db: &PanelDb, kind: &str) {
    if reported_once(kind) {
        let _ = db.with(|conn| unmark(conn, &format!("task:{kind}")));
    }
}

pub fn interrupted_tasks(db: &PanelDb) {
    let rows: Vec<(String, String)> = db
        .with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind FROM tasks WHERE status IN ('pending', 'running')
                   AND kind NOT LIKE 'system:self-update%' ORDER BY started_at",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })
        .unwrap_or_default();
    for msg in interrupted_messages(&rows) {
        notify(db, msg);
    }
}

fn interrupted_messages(rows: &[(String, String)]) -> Vec<Message> {
    let mut by_event: BTreeMap<&'static str, Vec<&(String, String)>> = BTreeMap::new();
    for row in rows.iter().filter(|r| reported(&r.1) && r.1 != crate::handlers::backups::AUTO_KIND) {
        by_event.entry(event_for_task(&row.1)).or_default().push(row);
    }
    by_event
        .into_iter()
        .map(|(event, rows)| {
            let names: Vec<String> = rows.iter().map(|(_, kind)| describe_task(kind)).collect();
            let subject = if rows.len() == 1 {
                format!("{} was cut short by an agent restart", names[0])
            } else {
                format!("{} tasks were cut short by an agent restart", rows.len())
            };
            let body = format!(
                "The panel's agent on {} restarted (a crash, a reboot or a restart by hand) while \
                 this was running, so it did not finish and is marked failed:\n{}\n\nRun it again \
                 from the panel. An app whose build was cut short gets its last working build back \
                 by itself.",
                host(),
                names.iter().map(|n| format!("- {n}")).collect::<Vec<_>>().join("\n")
            );
            let path = if rows.len() == 1 { format!("/tasks/{}", rows[0].0) } else { "/tasks".to_string() };
            Message::new(event, subject, body).look("Tasks", path)
        })
        .collect()
}

pub fn last_lines(s: &str, n: usize) -> &str {
    let s = s.trim_end();
    match s.rmatch_indices('\n').nth(n.saturating_sub(1)) {
        Some((i, _)) if n > 0 => &s[i + 1..],
        _ if n == 0 => "",
        _ => s,
    }
}

pub fn self_update_failed(db: &PanelDb, task_id: &str, log: &str) {
    let (subject, body) = if log.contains("the update was rolled back: the previous version is running again") {
        (
            "Panel update failed and was rolled back",
            "The panel update did not come up, so update.sh put the previous version back; it runs again.",
        )
    } else if log.contains("the update was rolled back") {
        (
            "Panel update failed; the rollback did not bring everything back up",
            "The panel update did not come up and update.sh put the previous version back, but not \
             every service started again. Check them on the Services page.",
        )
    } else {
        ("Panel update failed", "update.sh did not finish the panel update.")
    };
    notify(
        db,
        Message::new("task.fail", subject, format!("{body} Server: {}.", host()))
            .look("Tasks", format!("/tasks/{task_id}"))
            .detail("Last lines of the update log", last_lines(log, 15)),
    );
}

pub fn backup_overdue(db: &PanelDb, key: &str, every: &str, since: DateTime<Utc>) {
    problem(
        db,
        key,
        Message::new(
            "backup.fail",
            "No automatic backup finished in time",
            format!(
                "Automatic backups of {} are on ({every}), and none has finished since {}. The Backups \
                 page shows what the last one said. You hear about this again only after a backup has \
                 finished and the ones after it are late.",
                host(),
                fmt_time(since)
            ),
        )
        .look("Backups", "/backups"),
    );
}

pub fn backup_not_copied(db: &PanelDb, key: &str, why: &str) {
    problem(
        db,
        key,
        Message::new(
            "backup.fail",
            "A backup was not copied outside the server",
            format!(
                "The newest backup of {} could not be copied outside the server. {why} The backup on the \
                 server itself is fine, and the panel tries the copy again by itself. You hear about this \
                 again once a copy has worked and one fails anew.",
                host()
            ),
        )
        .look("Backups", "/backups"),
    );
}

pub fn cert_expiry(db: &PanelDb, domain: &str, days: i64) {
    let key = format!("cert.expiry:{domain}");
    if days >= 30 {
        resolved(db, &key);
    } else if days <= 14 {
        let when = if days < 0 {
            format!("expired {} days ago", -days)
        } else {
            format!("expires in {days} days")
        };
        problem(
            db,
            &key,
            Message::new(
                "ssl.fail",
                format!("Certificate for {domain} {when}"),
                format!(
                    "The certificate for {domain} on {} {when}, and automatic renewal has not \
                     replaced it. Browsers and mail clients warn about it once it has expired. \
                     The last SSL task on the Tasks page says why renewal failed; Renew on the \
                     Domains page tries again.",
                    host()
                ),
            )
            .look("Domains", "/domains"),
        );
    }
}

pub fn cert_cannot_start(db: &PanelDb, tenant: &str, why: &str) {
    problem(
        db,
        &format!("cert.start:{tenant}"),
        Message::new(
            "ssl.fail",
            format!("Mail certificate for mail.{tenant} cannot be renewed"),
            format!(
                "The certificate mail.{tenant} uses is close to expiry, and its renewal could not \
                 start on {}: the web server setup it needs failed. The panel tries again every day.",
                host()
            ),
        )
        .look("Domains", "/domains")
        .detail("Error", why),
    );
}

pub fn cert_started(db: &PanelDb, tenant: &str) {
    resolved(db, &format!("cert.start:{tenant}"));
}

pub fn privacy_applied(db: &PanelDb, problems: Vec<String>) {
    if problems.is_empty() {
        resolved(db, "privacy");
        return;
    }
    problem(
        db,
        "privacy",
        Message::new(
            "task.fail",
            "Privacy settings not fully in effect",
            format!(
                "Applying Settings > Privacy (log format and how long logs are kept) did not \
                 fully work on {}. Settings > Privacy shows which part.",
                host()
            ),
        )
        .look("Settings > Privacy", "/settings")
        .detail("What failed", problems.join("\n")),
    );
}

pub fn mail_settings_failed(db: &PanelDb, why: &str) {
    problem(
        db,
        "mail.settings",
        Message::new(
            "mail.fail",
            "Outgoing mail settings could not be applied",
            format!(
                "Postfix on {} could not be brought in line with the outgoing mail settings \
                 (which address mail leaves from). What was changed was put back, so mail goes \
                 out as before. Save the setting on Mailboxes again to see the error.",
                host()
            ),
        )
        .look("Mailboxes", "/mailboxes")
        .detail("Error", why),
    );
}

pub fn mail_settings_applied(db: &PanelDb) {
    resolved(db, "mail.settings");
}

pub fn mail_ipv6_dropped(db: &PanelDb, address: &str) {
    problem(
        db,
        "mail.ipv6",
        Message::new(
            "mail.fail",
            "Outgoing mail switched to IPv4 only",
            format!(
                "Mail on {} was sent over IPv6 from {address}, which is no longer usable here, so \
                 Postfix now sends over IPv4 only. Mail still goes out. If the server's IPv6 \
                 address changed, check the DNS records that publish it.",
                host()
            ),
        )
        .look("Mailboxes", "/mailboxes"),
    );
}

pub fn mail_ipv6_back(db: &PanelDb) {
    resolved(db, "mail.ipv6");
}

pub async fn monitor_loop(db: PanelDb) {
    loop {
        check_failed_units(&db).await;
        check_required_services(&db).await;
        check_disks(&db).await;
        check_mail_queue(&db).await;
        check_oom(&db).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

fn url_param(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn active_state(unit: &str) -> String {
    exec::run("systemctl", ["show", "-p", "ActiveState", "--value", "--", unit])
        .await
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default()
}

const FAILED: &str = "unit.failed:";

async fn check_failed_units(db: &PanelDb) {
    let Ok(out) = exec::run(
        "systemctl",
        ["list-units", "--state=failed", "--plain", "--no-legend", "--no-pager"],
    )
    .await
    else {
        return;
    };
    let seen: Vec<Seen> = out
        .stdout
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(|unit| Seen { key: format!("{FAILED}{unit}"), raise: true })
        .collect();
    let Some(changes) = reconcile_db(db, FAILED, &seen, 1) else {
        return;
    };
    for (key, since) in changes.raised {
        let unit = &key[FAILED.len()..];
        let journal = exec::run("journalctl", ["-u", unit, "-n", "20", "--no-pager", "-o", "short-iso"])
            .await
            .map(|o| o.stdout)
            .unwrap_or_default();
        report(
            db,
            &key,
            Message::new(
                "service.fail",
                format!("{unit} failed"),
                format!(
                    "{unit} stopped in the failed state on {}: systemd does not start it again by \
                     itself. Start it on the Services page once the cause is fixed; the Logs page \
                     has its journal.",
                    host()
                ),
            )
            .since(since)
            .look("Logs", format!("/logs?unit={}", url_param(unit)))
            .detail("Last journal lines", journal),
        );
    }
    for (key, since) in changes.cleared {
        let unit = &key[FAILED.len()..];
        let now = match active_state(unit).await.as_str() {
            "active" | "reloading" => "it runs again".to_string(),
            "activating" => "it is starting".to_string(),
            "" => "it is gone".to_string(),
            other => format!("it is {other} now"),
        };
        notify(
            db,
            Message::new(
                "service.ok",
                format!("{unit} is no longer failed"),
                format!("{unit} on {} left the failed state it entered at {}: {now}.", host(), fmt_time(since)),
            )
            .look("Services", "/services"),
        );
    }
}

const REQUIRED: &[(&str, &str, &str)] = &[
    ("nginx", "nginx.service", "nginx.service"),
    ("Postfix", "postfix@-.service", "postfix.service"),
    ("Dovecot", "dovecot.service", "dovecot.service"),
    ("MariaDB", "mariadb.service", "mariadb.service"),
    ("PowerDNS", "pdns.service", "pdns.service"),
    ("Rspamd", "rspamd.service", "rspamd.service"),
    ("fail2ban", "fail2ban.service", "fail2ban.service"),
    ("The panel", "vps-panel.service", "vps-panel.service"),
];

const DOWN: &str = "svc.down:";

#[derive(Debug, Default, Clone, PartialEq)]
struct UnitState {
    load: String,
    active: String,
    sub: String,
    file: String,
}

fn parse_show(out: &str) -> Vec<UnitState> {
    out.split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|block| {
            let field = |k: &str| {
                block
                    .lines()
                    .find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            UnitState {
                load: field("LoadState"),
                active: field("ActiveState"),
                sub: field("SubState"),
                file: field("UnitFileState"),
            }
        })
        .collect()
}

fn service_trouble(run: &UnitState, enable: &UnitState) -> Option<(String, bool)> {
    if run.load == "not-found" || run.load.is_empty() {
        return None;
    }
    let disabled = matches!(enable.file.as_str(), "disabled" | "masked") || run.load == "masked";
    let (running, raise, what) = match (run.active.as_str(), run.sub.as_str()) {
        ("active" | "reloading", _) => (true, true, ""),
        ("activating", "auto-restart") => (false, true, "keeps crashing and restarting"),
        ("activating" | "deactivating", _) => (false, false, "is starting or stopping"),
        ("failed", _) => (false, false, "has failed"),
        _ => (false, true, "is stopped"),
    };
    match (running, disabled) {
        (true, false) => None,
        (true, true) => Some(("is disabled: it does not start again after a reboot".to_string(), true)),
        (false, true) => Some((format!("{what} and disabled"), raise)),
        (false, false) => Some((what.to_string(), raise)),
    }
}

async fn check_required_services(db: &PanelDb) {
    let mut units: Vec<&str> = Vec::new();
    for (_, run, enable) in REQUIRED {
        units.push(run);
        units.push(enable);
    }
    let mut args = vec!["show", "--no-pager", "-p", "LoadState,ActiveState,SubState,UnitFileState", "--"];
    args.extend(units.iter().copied());
    let Ok(out) = exec::run("systemctl", args).await else {
        return;
    };
    let states = parse_show(&out.stdout);
    if states.len() != units.len() {
        return;
    }
    let mut trouble: HashMap<String, (&str, String)> = HashMap::new();
    let mut seen = Vec::new();
    let mut installed: HashMap<String, bool> = HashMap::new();
    for (i, (name, run, _)) in REQUIRED.iter().enumerate() {
        let (run_state, enable_state) = (&states[2 * i], &states[2 * i + 1]);
        let key = format!("{DOWN}{run}");
        installed.insert(key.clone(), run_state.load != "not-found");
        if let Some((what, raise)) = service_trouble(run_state, enable_state) {
            seen.push(Seen { key: key.clone(), raise });
            trouble.insert(key, (name, what));
        }
    }
    let Some(changes) = reconcile_db(db, DOWN, &seen, 2) else {
        return;
    };
    for (key, since) in changes.raised {
        let Some((name, what)) = trouble.get(&key) else { continue };
        let unit = &key[DOWN.len()..];
        report(
            db,
            &key,
            Message::new(
                "service.fail",
                format!("{name} {}", what.split(':').next().unwrap_or(what)),
                format!(
                    "{name} ({unit}) on {} {what}. The panel needs it running. Start or enable it \
                     on the Services page; the Logs page has its journal.",
                    host()
                ),
            )
            .since(since)
            .look("Services", "/services"),
        );
    }
    for (key, since) in changes.cleared {
        if !installed.get(&key).copied().unwrap_or(false) {
            continue;
        }
        let unit = &key[DOWN.len()..];
        let name = REQUIRED.iter().find(|r| r.1 == unit).map(|r| r.0).unwrap_or(unit);
        notify(
            db,
            Message::new(
                "service.ok",
                format!("{name} runs again"),
                format!(
                    "{name} ({unit}) on {} runs and is enabled again (reported at {}).",
                    host(),
                    fmt_time(since)
                ),
            )
            .look("Services", "/services"),
        );
    }
}

const DISK: &str = "disk:";
const DISK_RAISE: u32 = 90;
const DISK_CLEAR: u32 = 85;

#[derive(Debug, PartialEq)]
struct Fs {
    mount: String,
    used: Option<u32>,
    inodes: Option<u32>,
}

fn parse_df(out: &str) -> Vec<Fs> {
    let mut by_source: BTreeMap<String, Fs> = BTreeMap::new();
    for line in out.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let (Some(source), Some(_fstype), Some(pcent), Some(ipcent)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let mount = parts.collect::<Vec<_>>().join(" ");
        if mount.is_empty() || !mount.starts_with('/') {
            continue;
        }
        let pct = |s: &str| s.trim_end_matches('%').parse::<u32>().ok();
        let fs = Fs { mount, used: pct(pcent), inodes: pct(ipcent) };
        match by_source.get(source) {
            Some(have) if have.mount.len() <= fs.mount.len() => {}
            _ => {
                by_source.insert(source.to_string(), fs);
            }
        }
    }
    let mut list: Vec<Fs> = by_source.into_values().collect();
    list.sort_by(|a, b| a.mount.cmp(&b.mount));
    list
}

const DF_ARGS: &[&str] = &[
    "--output=source,fstype,pcent,ipcent,target",
    "-l",
    "-x", "tmpfs", "-x", "devtmpfs", "-x", "squashfs", "-x", "overlay",
    "-x", "efivarfs", "-x", "ramfs", "-x", "iso9660", "-x", "nsfs",
];

async fn check_disks(db: &PanelDb) {
    let script = format!("df {} 2>/dev/null; exit 0", DF_ARGS.join(" "));
    let Ok(out) = exec::run("sh", ["-c", script.as_str()]).await else {
        return;
    };
    let disks = parse_df(&out.stdout);
    if !disks.iter().any(|d| d.mount == "/") {
        return;
    }
    let mut seen = Vec::new();
    let mut now_pct: HashMap<String, u32> = HashMap::new();
    for fs in &disks {
        for (what, pct) in [("space", fs.used), ("inodes", fs.inodes)] {
            let Some(pct) = pct else { continue };
            let key = format!("{DISK}{what}:{}", fs.mount);
            now_pct.insert(key.clone(), pct);
            if pct >= DISK_CLEAR {
                seen.push(Seen { key, raise: pct >= DISK_RAISE });
            }
        }
    }
    let Some(changes) = reconcile_db(db, DISK, &seen, 1) else {
        return;
    };
    for (key, since) in changes.raised {
        let pct = now_pct.get(&key).copied().unwrap_or(0);
        let Some((what, mount)) = key[DISK.len()..].split_once(':') else { continue };
        let msg = if what == "space" {
            Message::new(
                "disk.full",
                format!("Disk {mount} is {pct}% full"),
                format!(
                    "The filesystem at {mount} on {} is {pct}% full. Databases, mail and deploys \
                     start failing when it fills up. The Dashboard shows what takes the space.",
                    host()
                ),
            )
        } else {
            Message::new(
                "disk.full",
                format!("Disk {mount}: {pct}% of its inodes used"),
                format!(
                    "The filesystem at {mount} on {} has used {pct}% of its inodes, the number of \
                     files it can hold. When they run out no file can be created, with space \
                     free: usually a cache, session or mail folder with very many small files.",
                    host()
                ),
            )
        };
        report(db, &key, msg.since(since).look("Dashboard", "/dashboard"));
    }
    for (key, since) in changes.cleared {
        let Some((what, mount)) = key[DISK.len()..].split_once(':') else { continue };
        let now = match now_pct.get(&key) {
            Some(p) if what == "space" => format!("{p}% full"),
            Some(p) => format!("{p}% of its inodes used"),
            None => "no longer mounted".to_string(),
        };
        notify(
            db,
            Message::new(
                "disk.ok",
                format!("Disk {mount} is {now}"),
                format!("The filesystem at {mount} on {} is {now} (reported at {}).", host(), fmt_time(since)),
            )
            .look("Dashboard", "/dashboard"),
        );
    }
}

const MAILQ: &str = "mail.queue";

#[derive(Debug, Default, PartialEq)]
struct Queue {
    waiting: usize,
    old: usize,
    oldest: Option<i64>,
    reasons: Vec<(String, usize)>,
}

const MAILQ_OLD: i64 = 6 * 3600;

fn parse_queue(out: &str, now: i64) -> Queue {
    let mut q = Queue::default();
    let mut reasons: HashMap<String, usize> = HashMap::new();
    for line in out.lines() {
        let Ok(m) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let queue = m["queue_name"].as_str().unwrap_or("");
        if queue == "hold" {
            continue;
        }
        q.waiting += 1;
        let arrival = m["arrival_time"].as_i64();
        if let Some(t) = arrival {
            q.oldest = Some(q.oldest.map_or(t, |o| o.min(t)));
        }
        if queue == "deferred" && arrival.is_some_and(|t| now - t > MAILQ_OLD) {
            q.old += 1;
        }
        for r in m["recipients"].as_array().into_iter().flatten() {
            if let Some(why) = r["delay_reason"].as_str().filter(|w| !w.is_empty()) {
                *reasons.entry(why.to_string()).or_default() += 1;
            }
        }
    }
    let mut reasons: Vec<(String, usize)> = reasons.into_iter().collect();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    reasons.truncate(5);
    q.reasons = reasons;
    q
}

fn queue_seen(q: &Queue) -> Option<Seen> {
    let raise = q.waiting >= 50 || q.old >= 3;
    let keep = q.waiting >= 25 || q.old >= 2;
    (raise || keep).then(|| Seen { key: format!("{MAILQ}:postfix"), raise })
}

async fn check_mail_queue(db: &PanelDb) {
    let Ok(out) = exec::run("postqueue", ["-j"]).await else {
        return;
    };
    let q = parse_queue(&out.stdout, Utc::now().timestamp());
    let seen: Vec<Seen> = queue_seen(&q).into_iter().collect();
    let Some(changes) = reconcile_db(db, MAILQ, &seen, 1) else {
        return;
    };
    for (key, since) in changes.raised {
        let oldest = q
            .oldest
            .and_then(|t| DateTime::from_timestamp(t, 0))
            .map(|t| format!(" The oldest has waited since {}.", fmt_time(t)))
            .unwrap_or_default();
        let reasons: Vec<String> = q.reasons.iter().map(|(why, n)| format!("{n} x {why}")).collect();
        report(
            db,
            &key,
            Message::new(
                "mail.fail",
                format!("Mail is stuck: {} messages in the queue", q.waiting),
                format!(
                    "{} messages wait in Postfix's queue on {}, {} of them deferred for over 6 \
                     hours: mail to those recipients is not getting through.{oldest} Track delivery \
                     on Mailboxes shows a receiver's answer; the Logs page has Postfix's journal \
                     (postfix@-.service).",
                    q.waiting,
                    host(),
                    q.old
                ),
            )
            .since(since)
            .look("Mailboxes", "/mailboxes")
            .detail("Postfix's reasons", reasons.join("\n")),
        );
    }
    for (_, since) in changes.cleared {
        notify(
            db,
            Message::new(
                "mail.ok",
                "The mail queue has cleared",
                format!(
                    "Postfix's queue on {} is down to {} messages, none stuck for hours (reported at {}).",
                    host(),
                    q.waiting,
                    fmt_time(since)
                ),
            )
            .look("Mailboxes", "/mailboxes"),
        );
    }
}

const OOM_CURSOR: &str = "oom.cursor";
const OOM_PENDING: &str = "oom.pending";
const OOM_SENT: &str = "oom.sent";
const OOM_EVERY: i64 = 3600;

fn parse_oom(out: &str, after_us: i64) -> (Vec<String>, i64) {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?:Out of memory|Memory cgroup out of memory): Killed process \d+ \(([^)]*)\)").unwrap()
    });
    let mut killed = Vec::new();
    let mut newest = after_us;
    for line in out.lines() {
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(ts) = e["__REALTIME_TIMESTAMP"].as_str().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        if ts <= after_us {
            continue;
        }
        newest = newest.max(ts);
        if let Some(c) = e["MESSAGE"].as_str().and_then(|m| re.captures(m)) {
            killed.push(c[1].to_string());
        }
    }
    (killed, newest)
}

async fn check_oom(db: &PanelDb) {
    let now = Utc::now();
    let get = |key: &str| -> Option<(String, Option<String>)> {
        db.with(|c| {
            c.query_row("SELECT since, value FROM notify_state WHERE key = ?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
        })
        .ok()
        .flatten()
    };
    let put = |key: &str, since: DateTime<Utc>, value: &str| {
        let _ = db.with(|c| {
            c.execute(
                "INSERT INTO notify_state (key, since, reported, value) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(key) DO UPDATE SET since = excluded.since, value = excluded.value",
                params![key, since.to_rfc3339(), value],
            )
        });
    };
    let Some(cursor) = get(OOM_CURSOR).and_then(|(_, v)| v?.parse::<i64>().ok()) else {
        put(OOM_CURSOR, now, &now.timestamp_micros().to_string());
        return;
    };
    let since = format!("@{}", cursor / 1_000_000);
    let Ok(out) = exec::run(
        "journalctl",
        ["_TRANSPORT=kernel", "--since", since.as_str(), "-o", "json", "--no-pager", "-q"],
    )
    .await
    else {
        return;
    };
    let (killed, newest) = parse_oom(&out.stdout, cursor);
    if newest != cursor {
        put(OOM_CURSOR, now, &newest.to_string());
    }
    let (mut first, mut pending): (DateTime<Utc>, BTreeMap<String, u32>) = match get(OOM_PENDING) {
        Some((since, Some(v))) => (parse_time(&since), serde_json::from_str(&v).unwrap_or_default()),
        _ => (now, BTreeMap::new()),
    };
    if pending.is_empty() {
        first = now;
    }
    for name in killed {
        *pending.entry(name).or_default() += 1;
    }
    if pending.is_empty() {
        return;
    }
    let last_sent = get(OOM_SENT).map(|(s, _)| parse_time(&s));
    if last_sent.is_some_and(|t| (now - t).num_seconds() < OOM_EVERY) {
        put(OOM_PENDING, first, &serde_json::to_string(&pending).unwrap_or_default());
        return;
    }
    let total: u32 = pending.values().sum();
    let list: Vec<String> = pending.iter().map(|(n, c)| if *c > 1 { format!("{n} ({c}x)") } else { n.clone() }).collect();
    notify(
        db,
        Message::new(
            "memory.oom",
            format!("Out of memory: {} killed", list.join(", ")),
            format!(
                "{} ran out of memory and the kernel killed {total} process{} to free some: {}. \
                 A service whose main process was killed restarts if it is set up to, or shows up \
                 as failed. The Dashboard shows memory use; Settings has swap.",
                host(),
                if total == 1 { "" } else { "es" },
                list.join(", ")
            ),
        )
        .since(first)
        .look("Dashboard", "/dashboard"),
    );
    put(OOM_SENT, now, "");
    let _ = db.with(|c| c.execute("DELETE FROM notify_state WHERE key = ?1", [OOM_PENDING]));
}

const PANEL_EVENTS: &[&str] = &["network.peer_down", "network.peer_up", "network.transfer_request"];

#[derive(Deserialize)]
pub struct SendReq {
    pub event: String,
    pub subject: String,
    pub body: String,
}

pub async fn send_event(
    State(state): State<AppState>,
    Json(req): Json<SendReq>,
) -> AgentResult<Json<OkResponse>> {
    let event = PANEL_EVENTS
        .iter()
        .copied()
        .find(|e| *e == req.event)
        .ok_or_else(|| AgentError::Invalid(format!("unknown event {}", req.event)))?;
    let subject: String = req.subject.chars().take(200).collect();
    let body: String = req.body.chars().take(4000).collect();
    notify(&state.panel_db, Message::new(event, subject, body).look("My Networks", "/networks"));
    Ok(Json(OkResponse::default()))
}

#[derive(Deserialize)]
pub struct TestReq {
    #[serde(default)]
    pub id: Option<i64>,
    pub channel: String,
    pub target: String,
    #[serde(default)]
    pub secret: Option<String>,
}

fn test_message() -> Message {
    Message::new(
        "test",
        "Test notification",
        format!(
            "This is a test from the panel on {}. It went out the way a real notification does; \
             if you can read it, this channel works.",
            host()
        ),
    )
    .look("Notifications", "/notifications")
    .detail(
        "Log lines",
        "A real notification puts the last lines of the task log or the service's journal here.",
    )
}

pub async fn check(Json(req): Json<TestReq>) -> AgentResult<Json<OkResponse>> {
    let ch = Channel {
        id: None,
        channel: req.channel,
        target: req.target,
        events: String::new(),
        secret: req.secret,
        log_lines: false,
    };
    check_channel(&ch).map_err(AgentError::Invalid)?;
    if ch.channel == agent_channel::CHANNEL {
        agent_channel::check_reachable(&ch).await.map_err(AgentError::Invalid)?;
    }
    Ok(Json(OkResponse::default()))
}

pub async fn test(
    State(state): State<AppState>,
    Json(req): Json<TestReq>,
) -> AgentResult<Json<OkResponse>> {
    let saved = match req.id {
        Some(id) => state.panel_db.with(|conn| read_channels(conn, Some(id)))?.into_iter().next(),
        None => None,
    };
    let ch = saved.unwrap_or(Channel {
        id: None,
        channel: req.channel,
        target: req.target,
        events: String::new(),
        secret: req.secret,
        log_lines: false,
    });
    check_channel(&ch).map_err(AgentError::Invalid)?;
    let msg = test_message();
    let result = deliver(&ch, email_from(&state.panel_db).as_deref(), &msg, &[]).await;
    if let Some(id) = ch.id {
        state.panel_db.with(|conn| {
            record(conn, id, msg.event, &result);
            Ok(())
        })?;
    }
    result.map_err(|why| AgentError::Other(anyhow::anyhow!(why)))?;
    Ok(Json(OkResponse::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_host_and_scheme_the_panel_has_now() {
        let env = "JWT_SECRET=x\nPANEL_HOST=Panel.Example.com\nCOOKIE_SECURE=1\n";
        assert_eq!(
            host_and_base(env, Some("old.example.com")),
            ("panel.example.com".to_string(), "https://panel.example.com".to_string())
        );
        let env = "PANEL_HOST=203.0.113.7\nCOOKIE_SECURE=0\n";
        assert_eq!(host_and_base(env, None).1, "http://203.0.113.7");
        assert_eq!(host_and_base("PANEL_HOST=\nCOOKIE_SECURE=1\n", Some("a.example")).0, "a.example");
        assert_eq!(host_and_base("", Some(" ")).0, "vps-panel");
        assert_eq!(host_and_base("PANEL_HOSTNAME=x.example\n", Some("a.example")).0, "a.example");
    }

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE notify_state (key TEXT PRIMARY KEY, since TEXT NOT NULL,
             seen INTEGER NOT NULL DEFAULT 1, reported INTEGER NOT NULL DEFAULT 0, value TEXT);",
        )
        .unwrap();
        c
    }

    fn seen(keys: &[(&str, bool)]) -> Vec<Seen> {
        keys.iter().map(|(k, r)| Seen { key: k.to_string(), raise: *r }).collect()
    }

    fn keys(v: &[(String, DateTime<Utc>)]) -> Vec<&str> {
        v.iter().map(|(k, _)| k.as_str()).collect()
    }

    fn msg() -> Message {
        Message::new("task.fail", "Backup failed", "Backup failed on the server.")
            .since(DateTime::parse_from_rfc3339("2026-11-24T10:03:00Z").unwrap().with_timezone(&Utc))
            .look("Tasks", "/tasks/abc")
            .detail("Last log lines", "connect to mx.example.net[192.0.2.7]:25: timed out\nuser@example.com refused")
    }

    #[test]
    fn telegram_token_and_chat_id() {
        assert!(is_bot_token("123:example_key-example_key"));
        assert!(!is_bot_token("123456789"));
        assert!(!is_bot_token("abc:example_key-example_key"));
        assert!(!is_bot_token("123:short"));
        assert!(!is_bot_token("123:example_key\"example_key"));
        assert!(is_chat_id("123456789"));
        assert!(is_chat_id("-1001234567890"));
        assert!(!is_chat_id("@someone"));
        assert!(!is_chat_id("-"));
    }

    #[test]
    fn task_kinds_map_to_events() {
        assert_eq!(event_for_task("ssl.renew:example.com"), "ssl.fail");
        assert_eq!(event_for_task("ssl.issue:example.com"), "ssl.fail");
        assert_eq!(event_for_task("sites.ssl:example.com"), "ssl.fail");
        assert_eq!(event_for_task("mail.ssl:example.com"), "ssl.fail");
        assert_eq!(event_for_task("backups.run"), "backup.fail");
        assert_eq!(event_for_task("backups.restore:abc"), "backup.fail");
        assert_eq!(event_for_task("apps.update:web"), "deploy.fail");
        assert_eq!(event_for_task("apps.recover:web"), "deploy.fail");
        assert_eq!(event_for_task("quick-install:n8n"), "task.fail");
        assert_eq!(event_for_task("system:self-update"), "task.fail");
        assert_eq!(event_for_task("db:import:shop"), "task.fail");
        for kind in ["ssl.renew:x", "backups.run", "apps.create:x", "system:swap"] {
            assert!(EVENTS.contains(&event_for_task(kind)));
        }
        assert_eq!(describe_task("ssl.renew:example.com"), "Certificate renewal for example.com");
        assert_eq!(describe_task("db:import:shop"), "Database import into shop");
        assert_eq!(describe_task("system:self-update"), "Panel update");
        assert_eq!(describe_task("tailscale:up"), "The task tailscale:up");
        assert!(!reported("tailscale:up") && reported("quick-install:tailscale"));
    }

    #[test]
    fn the_panel_lists_the_same_events() {
        let ts = include_str!("../../src/lib/notificationEvents.ts");
        let offered: Vec<&str> = ts
            .split("id: \"")
            .skip(1)
            .filter_map(|s| s.split('"').next())
            .collect();
        let mut a = offered.clone();
        a.sort();
        let mut b: Vec<&str> = EVENTS.to_vec();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn empty_event_list_means_all() {
        assert!(subscribes("", "ssl.fail"));
        assert!(subscribes(" , ", "disk.full"));
        assert!(subscribes("", "memory.oom"));
        assert!(subscribes("backup.fail, ssl.fail", "ssl.fail"));
        assert!(!subscribes("backup.fail", "ssl.fail"));
    }

    #[test]
    fn a_condition_is_reported_once_and_its_end_once() {
        let c = conn();
        let t = Utc::now();
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/", true)]), 1, t).unwrap();
        assert_eq!(ch, Changes::default());
        assert_eq!(reconcile(&c, "disk:", &seen(&[("disk:space:/", true)]), 1, t).unwrap(), Changes::default());
        assert_eq!(reconcile(&c, "disk:", &[], 1, t).unwrap(), Changes::default());
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/var", true)]), 1, t).unwrap();
        assert_eq!(keys(&ch.raised), ["disk:space:/var"]);
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/var", true)]), 1, t).unwrap();
        assert!(ch.raised.is_empty());
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/var", false)]), 1, t).unwrap();
        assert_eq!(ch, Changes::default());
        let ch = reconcile(&c, "disk:", &[], 1, t).unwrap();
        assert_eq!(keys(&ch.cleared), ["disk:space:/var"]);
        assert_eq!(reconcile(&c, "disk:", &[], 1, t).unwrap(), Changes::default());
        assert_eq!(reconcile(&c, "disk:", &seen(&[("disk:space:/var", false)]), 1, t).unwrap(), Changes::default());
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/var", true)]), 1, t).unwrap();
        assert_eq!(keys(&ch.raised), ["disk:space:/var"]);
        assert_eq!(reconcile(&c, "svc.down:", &[], 2, t).unwrap(), Changes::default());
        let ch = reconcile(&c, "disk:", &seen(&[("disk:space:/var", true)]), 1, t).unwrap();
        assert!(ch.raised.is_empty() && ch.cleared.is_empty());
    }

    #[test]
    fn a_stopped_service_is_reported_on_the_second_look() {
        let c = conn();
        let t0 = Utc::now();
        reconcile(&c, "svc.down:", &[], 2, t0).unwrap();
        let nginx = seen(&[("svc.down:nginx.service", true)]);
        assert_eq!(reconcile(&c, "svc.down:", &nginx, 2, t0).unwrap(), Changes::default());
        assert_eq!(reconcile(&c, "svc.down:", &[], 2, t0).unwrap(), Changes::default());
        reconcile(&c, "svc.down:", &nginx, 2, t0).unwrap();
        let t1 = t0 + chrono::Duration::minutes(5);
        let ch = reconcile(&c, "svc.down:", &nginx, 2, t1).unwrap();
        assert_eq!(keys(&ch.raised), ["svc.down:nginx.service"]);
        assert_eq!(ch.raised[0].1.timestamp(), t0.timestamp());
        assert!(reconcile(&c, "svc.down:", &nginx, 2, t1).unwrap().raised.is_empty());
        let failed = seen(&[("svc.down:nginx.service", false)]);
        assert_eq!(reconcile(&c, "svc.down:", &failed, 2, t1).unwrap(), Changes::default());
        let ch = reconcile(&c, "svc.down:", &[], 2, t1).unwrap();
        assert_eq!(keys(&ch.cleared), ["svc.down:nginx.service"]);
    }

    #[test]
    fn a_problem_nobody_received_is_reported_again_later() {
        let c = conn();
        let t = Utc::now();
        let disk = seen(&[("disk:space:/", true)]);
        let look = |at| reconcile(&c, "disk:", &disk, 1, at).unwrap();
        reconcile(&c, "disk:", &[], 1, t).unwrap();
        assert_eq!(keys(&look(t).raised), ["disk:space:/"]);

        assert_eq!(start_sending(&c, "disk:space:/").unwrap(), 0);
        assert!(look(t).raised.is_empty());
        not_sent(&c, "disk:space:/", Some(1), t).unwrap();
        assert!(look(t + chrono::Duration::minutes(4)).raised.is_empty());
        assert_eq!(keys(&look(t + chrono::Duration::minutes(6)).raised), ["disk:space:/"]);
        assert_eq!(start_sending(&c, "disk:space:/").unwrap(), 1);
        not_sent(&c, "disk:space:/", Some(2), t).unwrap();
        assert!(look(t + chrono::Duration::minutes(14)).raised.is_empty());
        let raised = look(t + chrono::Duration::minutes(16)).raised;
        assert_eq!(raised[0].1.timestamp(), t.timestamp());

        start_sending(&c, "disk:space:/").unwrap();
        sent(&c, "disk:space:/").unwrap();
        assert!(look(t + chrono::Duration::days(9)).raised.is_empty());
        assert_eq!(keys(&reconcile(&c, "disk:", &[], 1, t).unwrap().cleared), ["disk:space:/"]);
    }

    #[test]
    fn a_problem_that_ends_before_anyone_heard_of_it_sends_nothing() {
        let c = conn();
        let t = Utc::now();
        let disk = seen(&[("disk:space:/", true)]);
        reconcile(&c, "disk:", &[], 1, t).unwrap();
        for tried in [None, Some(1)] {
            assert_eq!(reconcile(&c, "disk:", &disk, 1, t).unwrap().raised.len(), 1);
            start_sending(&c, "disk:space:/").unwrap();
            not_sent(&c, "disk:space:/", tried, t).unwrap();
            assert!(reconcile(&c, "disk:", &[], 1, t).unwrap().cleared.is_empty());
        }
    }

    #[test]
    fn a_report_cut_off_by_a_restart_or_without_a_channel_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = PanelDb::open(&dir.path().join("panel.db")).unwrap();
        ensure_schema(&db).unwrap();
        let t = Utc::now();
        let mark = || db.with(|c| mark_once(c, "problem:cert.expiry:example.com", t)).unwrap();
        assert!(mark());
        db.with(|c| start_sending(c, "problem:cert.expiry:example.com")).unwrap();
        assert!(!mark());
        ensure_schema(&db).unwrap();
        assert!(mark());
        db.with(|c| start_sending(c, "problem:cert.expiry:example.com")).unwrap();
        db.with(|c| not_sent(c, "problem:cert.expiry:example.com", None, t)).unwrap();
        assert!(mark());
        db.with(|c| start_sending(c, "problem:cert.expiry:example.com")).unwrap();
        db.with(|c| sent(c, "problem:cert.expiry:example.com")).unwrap();
        ensure_schema(&db).unwrap();
        assert!(!mark());
    }

    #[test]
    fn a_restart_does_not_report_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("panel.db");
        let t = Utc::now();
        {
            let db = PanelDb::open(&path).unwrap();
            ensure_schema(&db).unwrap();
            db.with(|c| reconcile(c, "unit.failed:", &[], 1, t)).unwrap();
            let ch = db.with(|c| reconcile(c, "unit.failed:", &seen(&[("unit.failed:a.service", true)]), 1, t)).unwrap();
            assert_eq!(keys(&ch.raised), ["unit.failed:a.service"]);
            assert!(db.with(|c| mark_once(c, "task:ssl.renew:example.com", t)).unwrap());
        }
        let db = PanelDb::open(&path).unwrap();
        ensure_schema(&db).unwrap();
        let ch = db
            .with(|c| reconcile(c, "unit.failed:", &seen(&[("unit.failed:a.service", true), ("unit.failed:b.service", true)]), 1, t))
            .unwrap();
        assert_eq!(keys(&ch.raised), ["unit.failed:b.service"]);
        assert!(!db.with(|c| mark_once(c, "task:ssl.renew:example.com", t)).unwrap());
        assert!(db.with(|c| unmark(c, "task:ssl.renew:example.com")).unwrap().is_some());
        assert!(db.with(|c| mark_once(c, "task:ssl.renew:example.com", t)).unwrap());
    }

    #[test]
    fn required_service_states() {
        let st = |load: &str, active: &str, sub: &str, file: &str| UnitState {
            load: load.into(),
            active: active.into(),
            sub: sub.into(),
            file: file.into(),
        };
        let enabled = st("loaded", "active", "exited", "enabled");
        assert_eq!(service_trouble(&st("loaded", "active", "running", "enabled"), &enabled), None);
        assert_eq!(service_trouble(&st("not-found", "inactive", "dead", ""), &enabled), None);
        assert_eq!(
            service_trouble(&st("loaded", "inactive", "dead", "enabled"), &enabled),
            Some(("is stopped".into(), true))
        );
        assert_eq!(
            service_trouble(&st("loaded", "activating", "auto-restart", "enabled"), &enabled),
            Some(("keeps crashing and restarting".into(), true))
        );
        assert_eq!(service_trouble(&st("loaded", "failed", "failed", "enabled"), &enabled).unwrap().1, false);
        assert_eq!(service_trouble(&st("loaded", "activating", "start", "enabled"), &enabled).unwrap().1, false);
        let disabled = st("loaded", "inactive", "dead", "disabled");
        assert_eq!(
            service_trouble(&st("loaded", "inactive", "dead", "disabled"), &disabled),
            Some(("is stopped and disabled".into(), true))
        );
        assert!(service_trouble(&st("loaded", "active", "running", "disabled"), &disabled)
            .unwrap()
            .0
            .starts_with("is disabled"));

        let show = "LoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\n\n\
                    LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\n";
        let parsed = parse_show(show);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].active, "active");
        assert_eq!(parsed[1].load, "not-found");
    }

    #[test]
    fn disks_and_inodes() {
        let df = "Filesystem     Type Use% IUse% Mounted on\n\
                  /dev/sda1      ext4  91%    3% /\n\
                  /dev/sdb1      xfs   40%   92% /var/vmail\n\
                  /dev/sda1      ext4  91%    3% /srv/bind of root\n\
                  /dev/sdc1      btrfs 12%     - /data\n";
        let fs = parse_df(df);
        assert_eq!(
            fs,
            vec![
                Fs { mount: "/".into(), used: Some(91), inodes: Some(3) },
                Fs { mount: "/data".into(), used: Some(12), inodes: None },
                Fs { mount: "/var/vmail".into(), used: Some(40), inodes: Some(92) },
            ]
        );
        assert!(parse_df("").is_empty());
    }

    #[test]
    fn the_mail_queue() {
        let now = 1_800_000_000;
        let old = now - 7 * 3600;
        let line = |q: &str, t: i64, why: &str| {
            serde_json::json!({"queue_name": q, "queue_id": "A1", "arrival_time": t,
                "recipients": [{"address": "x@example.net", "delay_reason": why}]})
            .to_string()
        };
        let out = [
            line("deferred", old, "connect to mx.example.net[192.0.2.1]:25: Connection timed out"),
            line("deferred", old - 10, "connect to mx.example.net[192.0.2.1]:25: Connection timed out"),
            line("deferred", now - 60, "host said: 451 try later"),
            line("hold", old, ""),
            line("active", now, ""),
        ]
        .join("\n");
        let q = parse_queue(&out, now);
        assert_eq!((q.waiting, q.old, q.oldest), (4, 2, Some(old - 10)));
        assert_eq!(q.reasons[0].1, 2);
        assert!(queue_seen(&q).is_some_and(|s| !s.raise));
        let q3 = Queue { old: 3, ..Queue::default() };
        assert!(queue_seen(&q3).unwrap().raise);
        assert!(queue_seen(&Queue { waiting: 60, ..Queue::default() }).unwrap().raise);
        assert!(queue_seen(&Queue { waiting: 24, old: 1, ..Queue::default() }).is_none());
    }

    #[test]
    fn oom_kills_from_the_kernel_journal() {
        let e = |ts: i64, m: &str| serde_json::json!({"__REALTIME_TIMESTAMP": ts.to_string(), "MESSAGE": m}).to_string();
        let out = [
            e(100, "Out of memory: Killed process 77 (node) total-vm:1kB"),
            e(200, "Out of memory: Killed process 78 (mysqld) total-vm:1kB, anon-rss:2kB"),
            e(300, "Memory cgroup out of memory: Killed process 79 (php-fpm8.3) total-vm:1kB"),
            e(400, "eth0: link up"),
            "not json".to_string(),
        ]
        .join("\n");
        let (killed, newest) = parse_oom(&out, 100);
        assert_eq!(killed, ["mysqld", "php-fpm8.3"]);
        assert_eq!(newest, 400);
        assert_eq!(parse_oom("", 5), (vec![], 5));
    }

    #[test]
    fn log_lines_only_where_the_channel_takes_them() {
        let m = msg();
        let with = render_text(&m, true);
        let without = render_text(&m, false);
        assert!(with.contains("user@example.com") && with.contains("192.0.2.7"));
        assert!(!without.contains("user@example.com") && !without.contains("192.0.2.7"));
        assert!(without.contains("Log lines are left out"));
        for text in [&with, &without] {
            assert!(text.contains("Server: "));
            assert!(text.contains("When: 2026-11-24 10:03 UTC"));
            assert!(text.contains("In the panel: Tasks, https://"));
        }
        let tg = telegram_text(&m, false);
        assert!(tg.starts_with("[") && tg.contains("] Backup failed\n\nBackup failed on the server."));
        assert!(!tg.contains("192.0.2.7"));
        let hook = webhook_payload(&m, false);
        for field in ["message", "text", "content"] {
            assert!(!hook[field].as_str().unwrap().contains("user@example.com"), "{field}");
        }
        assert!(webhook_payload(&m, true)["message"].as_str().unwrap().contains("user@example.com"));
        assert!(hook["link"].as_str().unwrap().ends_with("/tasks/abc"));

        let email = Channel {
            id: None,
            channel: "email".into(),
            target: "ops@example.com".into(),
            events: String::new(),
            secret: None,
            log_lines: false,
        };
        assert!(email.with_detail());
        assert!(!Channel { channel: "telegram".into(), ..email.clone() }.with_detail());
        assert!(Channel { channel: "webhook".into(), log_lines: true, ..email }.with_detail());
    }

    #[test]
    fn long_messages_keep_their_head_and_the_last_log_lines() {
        let lines: Vec<String> = (0..2000).map(|i| format!("line {i} 😀")).collect();
        let m = msg().detail("Last log lines", lines.join("\n"));
        let tg = telegram_text(&m, true);
        assert!(utf16_len(&tg) <= TELEGRAM_MAX, "{}", utf16_len(&tg));
        assert!(tg.contains("Backup failed on the server."));
        assert!(tg.contains("(the last ones)"));
        assert!(tg.ends_with("line 1999 😀"));
        let wide = Message::new("task.fail", "x", "😀".repeat(3000));
        assert!(utf16_len(&telegram_text(&wide, false)) <= TELEGRAM_MAX);
        let text = webhook_payload(&m, true)["text"].as_str().unwrap().to_string();
        assert!(text.len() <= WEBHOOK_TEXT_MAX);
        assert!(text.ends_with("line 1999 😀"));
        let one = msg().detail("Last log lines", "y".repeat(10_000));
        let tg = telegram_text(&one, true);
        assert!(utf16_len(&tg) <= TELEGRAM_MAX && tg.ends_with(" [...]"));
    }

    #[test]
    fn email_headers() {
        assert_eq!(encode_header("plain subject"), "plain subject");
        let enc = encode_header("[h] Сервер упал: ошибка при обновлении всех пакетов");
        assert!(enc.starts_with("=?UTF-8?B?") && enc.is_ascii());
        for word in enc.split("\n ") {
            assert!(word.len() <= 75, "{word}");
        }
        let long = msg().detail("Last log lines", "z".repeat(5000));
        let text = email_text(&long, Some("alerts@example.com"), "ops@example.com");
        let (head, body) = text.split_once("\n\n").unwrap();
        assert!(head.contains("From: \""));
        assert!(head.contains("\nTo: ops@example.com\nSubject: ["));
        assert!(head.contains("Auto-Submitted: auto-generated"));
        assert!(body.contains("zzzz [...]"), "email keeps the log lines, each cut short");
        assert!(text.lines().all(|l| l.len() <= 998));
        assert!(email_text(&msg(), None, "ops@example.com").contains("user@example.com"));
        assert!(!email_text(&msg(), None, "ops@example.com").contains("From:"));
    }

    #[tokio::test]
    #[ignore = "needs a scratch Postfix: MAIL_CONFIG=<copy of /etc/postfix> cargo test -- --ignored"]
    async fn email_through_a_scratch_postfix() {
        let conf = std::env::var("MAIL_CONFIG").expect("MAIL_CONFIG");
        assert_ne!(conf.trim_end_matches('/'), "/etc/postfix", "never the real one");
        let m = Message::new("service.fail", "Сервер: nginx is stopped", "nginx (nginx.service) is stopped.")
            .look("Services", "/services")
            .detail("Last journal lines", "x".repeat(3000) + "\n.\nlast line");
        let note = send_email("ops@example.com", Some("alerts@example.com"), &m).await.unwrap();
        assert!(note.unwrap().contains("not running"));
    }

    #[test]
    fn delivery_answers() {
        assert_eq!(webhook_answer("ok\n200 "), Ok(None));
        assert_eq!(webhook_answer("\n204 "), Ok(None));
        let moved = webhook_answer("\n301 https://hooks.example.com/new").unwrap_err();
        assert!(moved.retry.is_none() && moved.why.contains("https://hooks.example.com/new"), "{}", moved.why);
        assert!(webhook_answer("no_service\n404 ").unwrap_err().retry.is_none());
        assert!(webhook_answer("busy\n503 ").unwrap_err().retry.is_some());
        assert!(webhook_answer("\n429 ").unwrap_err().retry.is_some());
        assert_eq!(telegram_answer(r#"{"ok":true,"result":{}}"#), Ok(None));
        let slow = telegram_answer(r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":40}}"#)
            .unwrap_err();
        assert_eq!(slow.retry, Some(Duration::from_secs(40)));
        let gone = telegram_answer(r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#).unwrap_err();
        assert_eq!(gone, Fail::permanent("Telegram: Bad Request: chat not found"));
        let d = [Duration::from_secs(30), Duration::from_secs(300)];
        assert_eq!(next_wait(1, &Fail::transient("x"), &d), Some(Duration::from_secs(30)));
        assert_eq!(next_wait(2, &slow, &d), Some(Duration::from_secs(300)));
        let long = Fail { why: "x".into(), retry: Some(Duration::from_secs(9999)) };
        assert_eq!(next_wait(1, &long, &d), Some(RETRY_MAX));
        assert_eq!(next_wait(3, &Fail::transient("x"), &d), None);
        assert_eq!(next_wait(1, &Fail::permanent("x"), &d), None);
    }

    #[test]
    fn last_lines_of_a_log() {
        assert_eq!(last_lines("a\nb\nc\n", 2), "b\nc");
        assert_eq!(last_lines("a\nb", 5), "a\nb");
        assert_eq!(last_lines("a\nb", 0), "");
    }

    #[test]
    fn interrupted_tasks_are_one_message_per_event() {
        let rows = vec![
            ("1".to_string(), "backups.run".to_string()),
            ("2".to_string(), "apps.update:web".to_string()),
            ("3".to_string(), "apps.create:shop".to_string()),
        ];
        let msgs = interrupted_messages(&rows);
        assert_eq!(msgs.len(), 2);
        let deploy = msgs.iter().find(|m| m.event == "deploy.fail").unwrap();
        assert_eq!(deploy.subject, "2 tasks were cut short by an agent restart");
        assert!(deploy.body.contains("- Update of the app web\n- Deploy of the app shop"));
        let backup = msgs.iter().find(|m| m.event == "backup.fail").unwrap();
        assert_eq!(backup.subject, "Backup was cut short by an agent restart");
        assert_eq!(backup.look.as_ref().unwrap().1, "/tasks/1");
    }

    #[test]
    fn channels_read_before_and_after_the_panel_migration() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE notifications (id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL,
             target TEXT NOT NULL, events TEXT NOT NULL, secret TEXT);
             INSERT INTO notifications (channel, target, events) VALUES ('webhook', 'https://h.example/x', '');",
        )
        .unwrap();
        let before = read_channels(&c, None).unwrap();
        assert!(before[0].log_lines, "before the migration every channel got log lines");
        record(&c, 1, "test", &Ok(None));
        c.execute_batch(
            "ALTER TABLE notifications ADD COLUMN log_lines INTEGER NOT NULL DEFAULT 1;
             ALTER TABLE notifications ADD COLUMN last_at TEXT;
             ALTER TABLE notifications ADD COLUMN last_event TEXT;
             ALTER TABLE notifications ADD COLUMN last_ok INTEGER;
             ALTER TABLE notifications ADD COLUMN last_detail TEXT;
             INSERT INTO notifications (channel, target, events, log_lines) VALUES ('webhook', 'https://h.example/y', 'ssl.fail', 0);",
        )
        .unwrap();
        let after = read_channels(&c, None).unwrap();
        assert!(after[0].log_lines && !after[1].log_lines);
        assert_eq!(read_channels(&c, Some(2)).unwrap()[0].target, "https://h.example/y");
        record(&c, 2, "ssl.fail", &Err("the webhook answered 500".into()));
        let (ok, detail): (i64, String) = c
            .query_row("SELECT last_ok, last_detail FROM notifications WHERE id = 2", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((ok, detail.as_str()), (0, "the webhook answered 500"));
    }

    #[test]
    fn webhook_url_goes_into_a_private_curl_config() {
        let f = curl_url_file(r#"https://hooks.example.com/services/T0/B0/se"cr\et"#).unwrap();
        assert_eq!(
            std::fs::read_to_string(f.path()).unwrap(),
            "url = \"https://hooks.example.com/services/T0/B0/se\\\"cr\\\\et\"\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(f.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "only its owner reads it");
        }
        let path = f.path().to_path_buf();
        drop(f);
        assert!(!path.exists());
    }

    fn hook(url: &str) -> Channel {
        Channel {
            id: None,
            channel: "webhook".into(),
            target: url.into(),
            events: String::new(),
            secret: None,
            log_lines: false,
        }
    }

    #[tokio::test]
    async fn a_webhook_url_with_a_line_break_is_refused() {
        let url = "https://hooks.example.com/x\noutput = \"/tmp/y\"";
        assert!(deliver(&hook(url), None, &msg(), &[]).await.is_err());
    }

    fn listen(answers: Vec<&'static str>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut got = Vec::new();
            for answer in answers {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap();
                    req.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&req).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                s.write_all(answer.as_bytes()).unwrap();
                got.push(String::from_utf8_lossy(&req).into_owned());
            }
            got
        });
        (port, server)
    }

    fn have_curl() -> bool {
        std::process::Command::new("curl").arg("--version").output().is_ok()
    }

    #[tokio::test]
    async fn webhook_posts_the_payload_to_the_url_as_typed() {
        if !have_curl() {
            return;
        }
        let (port, server) = listen(vec!["HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"]);
        let url = format!("http://127.0.0.1:{port}/hook/{{a,b}}?ids[]=1");
        let m = Message::new("test", "Subject", "Body \"quoted\"\nline 2").detail("Log", "secret@example.com");
        deliver(&hook(&url), None, &m, &[]).await.unwrap();
        let req = server.join().unwrap().remove(0);
        assert!(req.starts_with("POST /hook/{a,b}?ids[]=1 HTTP/1.1\r\n"), "{req}");
        assert!(req.to_ascii_lowercase().contains("content-type: application/json"), "{req}");
        let body = req.split_once("\r\n\r\n").unwrap().1;
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["event"], "test");
        assert!(v["message"].as_str().unwrap().starts_with("Body \"quoted\"\nline 2\n\nServer: "));
        assert!(v["text"].as_str().unwrap().contains("] Subject\nBody \"quoted\"\nline 2"));
        assert!(!body.contains("secret@example.com"));
    }

    #[tokio::test]
    async fn webhook_retries_a_server_error_and_refuses_a_redirect() {
        if !have_curl() {
            return;
        }
        let (port, server) = listen(vec![
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy",
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let url = format!("http://127.0.0.1:{port}/hook");
        let zero = [Duration::ZERO, Duration::ZERO];
        assert_eq!(deliver(&hook(&url), None, &msg(), &zero).await, Ok(None));
        assert_eq!(server.join().unwrap().len(), 2);

        let (port, server) = listen(vec![
            "HTTP/1.1 301 Moved Permanently\r\nLocation: https://example.com/new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let url = format!("http://127.0.0.1:{port}/hook");
        let err = deliver(&hook(&url), None, &msg(), &zero).await.unwrap_err();
        assert!(err.contains("301") && err.contains("https://example.com/new"), "{err}");
        assert_eq!(server.join().unwrap().len(), 1);

        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let err = deliver(&hook(&format!("http://127.0.0.1:{port}/")), None, &msg(), &zero).await.unwrap_err();
        assert!(err.ends_with("(after 3 tries)"), "{err}");
    }
}
