use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::handlers::mail::mail_conn;
use crate::handlers::mail_check::{self, Dig, Spf};
use crate::server_ip::{self, Ipv4Facts, Ipv6Facts};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use mysql_async::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const SENDER_MAPS: &str = "sender_dependent_default_transport_maps";
const BIND4: &str = "smtp_bind_address";
const BIND4_PIN: &str = "vps_panel_smtp_bind_address";

static APPLY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Ipv4,
    Ipv6,
}

impl Protocol {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "ipv4" => Some(Protocol::Ipv4),
            "ipv6" => Some(Protocol::Ipv6),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Protocol::Ipv4 => "ipv4",
            Protocol::Ipv6 => "ipv6",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Ipv4,
    Ipv6,
    Ipv4Only,
}

impl Route {
    const ALL: [Route; 3] = [Route::Ipv4, Route::Ipv6, Route::Ipv4Only];

    fn first(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Ipv4 => Route::Ipv4,
            Protocol::Ipv6 => Route::Ipv6,
        }
    }

    fn service(self) -> &'static str {
        match self {
            Route::Ipv4 => "smtp-ipv4",
            Route::Ipv6 => "smtp-ipv6",
            Route::Ipv4Only => "smtp-ipv4only",
        }
    }

    fn setting(self) -> &'static str {
        match self {
            Route::Ipv4 => "smtp_address_preference=ipv4",
            Route::Ipv6 => "smtp_address_preference=ipv6",
            Route::Ipv4Only => "inet_protocols=ipv4",
        }
    }

    fn protocol(self) -> Protocol {
        match self {
            Route::Ipv6 => Protocol::Ipv6,
            Route::Ipv4 | Route::Ipv4Only => Protocol::Ipv4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Preference {
    Default,
    Ipv4,
    Ipv6,
}

impl Preference {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "default" => Some(Preference::Default),
            "ipv4" => Some(Preference::Ipv4),
            "ipv6" => Some(Preference::Ipv6),
            _ => None,
        }
    }

    pub(crate) fn from_db(s: &str) -> Self {
        Self::parse(s.trim()).unwrap_or(Preference::Default)
    }

    fn as_str(self) -> &'static str {
        match self {
            Preference::Default => "default",
            Preference::Ipv4 => "ipv4",
            Preference::Ipv6 => "ipv6",
        }
    }

    fn protocol(self) -> Option<Protocol> {
        match self {
            Preference::Default => None,
            Preference::Ipv4 => Some(Protocol::Ipv4),
            Preference::Ipv6 => Some(Protocol::Ipv6),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MailIpDomain {
    pub name: String,
    pub preference: Preference,
    pub effective: Protocol,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MailIpSettings {
    pub default_protocol: Protocol,
    pub server_ipv4: Option<String>,
    pub server_ipv6: Option<String>,
    pub domains: Vec<MailIpDomain>,
    pub notes: Vec<String>,
    pub ipv6_active: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct DomainPref {
    name: String,
    preference: Preference,
    forced: bool,
}

impl DomainPref {
    fn forced_ipv6(&self) -> bool {
        self.forced && self.preference == Preference::Ipv6
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Service {
    name: String,
    kind: String,
    chroot: String,
    command: String,
    overrides: Vec<(String, String)>,
    line: String,
}

impl Service {
    fn setting(&self, name: &str) -> Option<&str> {
        self.overrides
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Postfix {
    preference: String,
    inet_protocols: String,
    bind6: Option<String>,
    bind4_raw: String,
    bind4_pin: Option<String>,
    pin_left_over: bool,
    bind_enforce: Option<String>,
    sender_maps: String,
    relayhost: String,
    myhostname: String,
    services: Vec<Service>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Bind4 {
    Unset,
    Ours(Option<String>),
    ByHand(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Sending {
    Ipv4Only,
    Pinned(String),
    Unpinned,
}

fn allows_ipv6(inet_protocols: &str) -> bool {
    inet_protocols
        .split(|c: char| c == ',' || c.is_whitespace())
        .any(|p| matches!(p.trim().to_ascii_lowercase().as_str(), "all" | "ipv6"))
}

impl Postfix {
    fn service(&self, name: &str) -> Option<&Service> {
        self.services
            .iter()
            .find(|s| s.name == name && s.kind == "unix")
    }

    fn sending(&self) -> Sending {
        let smtp_ipv4_only = self
            .service("smtp")
            .and_then(|s| s.setting("inet_protocols"))
            .is_some_and(|v| !allows_ipv6(v));
        if smtp_ipv4_only || !allows_ipv6(&self.inet_protocols) {
            return Sending::Ipv4Only;
        }
        match &self.bind6 {
            Some(addr) => Sending::Pinned(addr.clone()),
            None => Sending::Unpinned,
        }
    }

    fn forced_only(&self) -> Option<&str> {
        let routed = applied_entries(&self.sender_maps)
            .values()
            .any(|r| *r == Route::Ipv6);
        match (self.sending(), &self.bind6) {
            (Sending::Ipv4Only, Some(addr)) if routed && allows_ipv6(&self.inet_protocols) => Some(addr),
            _ => None,
        }
    }

    fn default_protocol(&self) -> Protocol {
        if self.preference == "ipv6" {
            Protocol::Ipv6
        } else {
            Protocol::Ipv4
        }
    }

    fn bind4(&self) -> Bind4 {
        let raw = self.bind4_raw.trim();
        if raw.is_empty() {
            Bind4::Unset
        } else if is_pin_reference(raw) {
            Bind4::Ours(self.bind4_pin.clone())
        } else {
            let bare = raw.trim_start_matches('[').trim_end_matches(']');
            Bind4::ByHand(server_ip::parse_ipv4(bare).unwrap_or_else(|| raw.to_string()))
        }
    }
}

fn is_pin_reference(raw: &str) -> bool {
    let raw = raw.trim();
    raw.strip_prefix('$')
        .map(|name| name.trim_start_matches('{').trim_end_matches('}'))
        == Some(BIND4_PIN)
}

fn main_cf_defines(main_cf: &str, name: &str) -> bool {
    main_cf
        .lines()
        .filter_map(|l| l.split_once('='))
        .any(|(k, _)| k.trim_end() == name)
}

fn parse_postconf(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

fn parse_master(output: &str) -> Vec<Service> {
    let mut services = Vec::new();
    for line in output.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 8 || t[0].starts_with('#') {
            continue;
        }
        let mut overrides = Vec::new();
        let mut i = 8;
        while i < t.len() {
            let mut setting: Option<String> = None;
            if t[i] == "-o" {
                i += 1;
                if t.get(i).is_some_and(|s| s.starts_with('{')) {
                    let mut parts = Vec::new();
                    while i < t.len() {
                        parts.push(t[i]);
                        if t[i].ends_with('}') {
                            break;
                        }
                        i += 1;
                    }
                    let joined = parts.join(" ");
                    let inner = joined.trim_start_matches('{').trim_end_matches('}');
                    setting = Some(inner.trim().to_string());
                } else {
                    setting = t.get(i).map(|s| s.to_string());
                }
            } else if let Some(rest) = t[i].strip_prefix("-o") {
                setting = Some(rest.to_string());
            }
            if let Some((k, v)) = setting.as_deref().and_then(|s| s.split_once('=')) {
                overrides.push((k.trim().to_string(), v.trim().to_string()));
            }
            i += 1;
        }
        services.push(Service {
            name: t[0].to_string(),
            kind: t[1].to_string(),
            chroot: t[4].to_string(),
            command: t[7].to_string(),
            overrides,
            line: line.trim().to_string(),
        });
    }
    services
}

fn postfix_from(main: &str, myhostname: &str, bind_enforce: Option<&str>, master: &str) -> Postfix {
    let main = parse_postconf(main);
    let get = |name: &str| main.get(name).cloned().unwrap_or_default();
    let bind4_raw = get(BIND4);
    let bind4_pin = server_ip::parse_ipv4(&get(BIND4_PIN)).filter(|_| is_pin_reference(&bind4_raw));
    Postfix {
        preference: get("smtp_address_preference").to_ascii_lowercase(),
        inet_protocols: get("inet_protocols"),
        bind6: server_ip::parse_ipv6(&get("smtp_bind_address6")),
        bind4_raw,
        bind4_pin,
        pin_left_over: false,
        bind_enforce: bind_enforce
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty()),
        sender_maps: get(SENDER_MAPS),
        relayhost: get("relayhost"),
        myhostname: myhostname.trim().to_ascii_lowercase(),
        services: parse_master(master),
    }
}

async fn postconf(args: &[&str]) -> AgentResult<String> {
    match exec::run("postconf", args.iter().copied()).await {
        Ok(out) => Ok(out.stdout),
        Err(AgentError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Err(AgentError::Other(
            anyhow::anyhow!("Postfix is not installed on this server"),
        )),
        Err(e) => Err(e),
    }
}

async fn read_postfix() -> AgentResult<Postfix> {
    let main = postconf(&[
        "smtp_address_preference",
        "inet_protocols",
        "smtp_bind_address6",
        BIND4,
        BIND4_PIN,
        SENDER_MAPS,
        "relayhost",
        "config_directory",
    ])
    .await?;
    let myhostname = postconf(&["-xh", "myhostname"]).await.unwrap_or_default();
    let enforce = postconf(&["-h", "smtp_bind_address_enforce"]).await.ok();
    let master = postconf(&["-M"]).await?;
    let mut postfix = postfix_from(&main, &myhostname, enforce.as_deref(), &master);
    if !matches!(postfix.bind4(), Bind4::Ours(_)) {
        let dir = std::env::var("MAIL_CONFIG")
            .ok()
            .filter(|dir| !dir.is_empty())
            .or_else(|| parse_postconf(&main).remove("config_directory"))
            .unwrap_or_default();
        let main_cf = tokio::fs::read_to_string(std::path::Path::new(&dir).join("main.cf")).await;
        postfix.pin_left_over = main_cf.is_ok_and(|text| main_cf_defines(&text, BIND4_PIN));
    }
    Ok(postfix)
}

fn split_tables(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0u32;
    for c in value.chars() {
        match c {
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            c if depth == 0 && (c == ',' || c.is_whitespace()) => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn build_table(entries: &BTreeMap<String, Route>) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let body = entries
        .iter()
        .map(|(domain, route)| format!("@{domain}={}:", route.service()))
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("inline:{{{body}}}"))
}

fn parse_table(table: &str) -> Option<BTreeMap<String, Route>> {
    let body = table.strip_prefix("inline:{")?.strip_suffix('}')?;
    let mut out = BTreeMap::new();
    for pair in body
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=')?;
        let route = Route::ALL
            .into_iter()
            .find(|r| value.strip_suffix(':') == Some(r.service()))?;
        out.insert(key.strip_prefix('@')?.to_string(), route);
    }
    (!out.is_empty()).then_some(out)
}

fn sender_maps_value(current: &str, entries: &BTreeMap<String, Route>) -> String {
    let mut tables: Vec<String> = split_tables(current)
        .into_iter()
        .filter(|t| parse_table(t).is_none())
        .collect();
    tables.extend(build_table(entries));
    tables.join(", ")
}

fn applied_entries(sender_maps: &str) -> BTreeMap<String, Route> {
    split_tables(sender_maps)
        .iter()
        .filter_map(|t| parse_table(t))
        .flatten()
        .collect()
}

fn applied_holds(sender_maps: &str) -> BTreeSet<String> {
    applied_entries(sender_maps)
        .into_iter()
        .filter(|(_, route)| *route == Route::Ipv4Only)
        .map(|(name, _)| name)
        .collect()
}

fn fit_for_main_cf(name: &str) -> bool {
    crate::validate::is_safe_subdomain(name)
}

fn routes(domains: &[DomainPref], held: &BTreeSet<String>) -> BTreeMap<String, Route> {
    domains
        .iter()
        .filter(|d| fit_for_main_cf(&d.name))
        .filter_map(|d| {
            let route = if held.contains(&d.name) && !d.forced_ipv6() {
                Route::Ipv4Only
            } else {
                Route::first(d.preference.protocol()?)
            };
            Some((d.name.clone(), route))
        })
        .collect()
}

fn domains_to_look_up(
    domains: &[DomainPref],
    added: Option<&str>,
    off: &BTreeSet<String>,
) -> Vec<String> {
    domains
        .iter()
        .filter(|d| fit_for_main_cf(&d.name) && !d.forced_ipv6() && !off.contains(&d.name))
        .filter(|d| added.is_none_or(|name| name == d.name))
        .map(|d| d.name.clone())
        .collect()
}

fn held_domains(
    domains: &[DomainPref],
    spf: &[(String, Spf)],
    established: bool,
    held_now: &BTreeSet<String>,
    added: Option<&str>,
    off: &BTreeSet<String>,
) -> BTreeSet<String> {
    domains
        .iter()
        .filter(|d| fit_for_main_cf(&d.name) && !d.forced_ipv6())
        .filter(|d| {
            if off.contains(&d.name) {
                return true;
            }
            match spf.iter().find(|(name, _)| *name == d.name).map(|(_, r)| r) {
                Some(Spf::Pass) | Some(Spf::NoRecord) => false,
                Some(Spf::Unknown(_)) | None => {
                    !established || added == Some(d.name.as_str()) || held_now.contains(&d.name)
                }
                Some(_) => true,
            }
        })
        .map(|d| d.name.clone())
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
enum Ipv6Use {
    Off,
    From(String),
    ForcedOnly(String),
    Untouched,
}

#[derive(Debug, Clone, PartialEq)]
enum Pin4 {
    To(String),
    Off,
    Keep,
}

#[derive(Debug, Clone, PartialEq)]
struct Desired {
    preference: Option<Protocol>,
    ipv6: Ipv6Use,
    entries: BTreeMap<String, Route>,
    pin4: Pin4,
}

#[derive(Debug, Default, PartialEq)]
struct Plan {
    drop: Vec<String>,
    early: Vec<String>,
    master: Vec<Vec<String>>,
    late: Vec<String>,
    open: Vec<Vec<String>>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.drop.is_empty()
            && self.early.is_empty()
            && self.master.is_empty()
            && self.late.is_empty()
            && self.open.is_empty()
    }
}

fn name_of(setting: &str) -> &str {
    setting.split('=').next().unwrap_or(setting).trim()
}

fn service_sends(s: &Service, route: Route) -> bool {
    let limited = s.setting("inet_protocols");
    let first = s.setting("smtp_address_preference");
    s.command == "smtp"
        && match route {
            Route::Ipv4 => first == Some("ipv4") && limited.is_none(),
            Route::Ipv6 => first == Some("ipv6") && limited.is_none(),
            Route::Ipv4Only => limited == Some("ipv4"),
        }
}

fn plan(now: &Postfix, want: &Desired) -> Plan {
    let mut p = Plan::default();
    if let Some(pref) = want.preference {
        if now.preference != pref.as_str() {
            p.early
                .push(format!("smtp_address_preference = {}", pref.as_str()));
        }
    }

    match (&want.pin4, now.bind4()) {
        (Pin4::To(addr), Bind4::Unset) => {
            p.early.push(format!("{BIND4_PIN} = {addr}"));
            p.early.push(format!("{BIND4} = ${BIND4_PIN}"));
        }
        (Pin4::To(addr), Bind4::Ours(at)) if at.as_deref() != Some(addr.as_str()) => {
            p.early.push(format!("{BIND4_PIN} = {addr}"));
        }
        (Pin4::Off, Bind4::Ours(_)) => {
            p.drop.push(BIND4.to_string());
            p.drop.push(BIND4_PIN.to_string());
        }
        _ => {}
    }
    if now.pin_left_over
        && !p.drop.iter().any(|name| name == BIND4_PIN)
        && !p.early.iter().any(|setting| name_of(setting) == BIND4_PIN)
    {
        p.drop.push(BIND4_PIN.to_string());
    }

    let entries = match want.ipv6 {
        Ipv6Use::From(_) | Ipv6Use::ForcedOnly(_) => want.entries.clone(),
        _ => BTreeMap::new(),
    };
    let maps = sender_maps_value(&now.sender_maps, &entries);
    let maps_changed = maps != split_tables(&now.sender_maps).join(", ");
    let smtp_clients = ["smtp", "relay"]
        .into_iter()
        .filter_map(|name| now.service(name))
        .filter(|s| s.command == "smtp");

    match &want.ipv6 {
        Ipv6Use::From(addr) | Ipv6Use::ForcedOnly(addr) => {
            if now.bind6.as_deref() != Some(addr.as_str()) {
                p.early.push(format!("smtp_bind_address6 = {addr}"));
            }
            if now.bind_enforce.as_deref().is_some_and(|v| v != "yes") {
                p.early.push("smtp_bind_address_enforce = yes".to_string());
            }
            let chroot = now
                .service("smtp")
                .map(|s| s.chroot.clone())
                .unwrap_or_else(|| "n".to_string());
            for route in Route::ALL {
                if !entries.values().any(|r| *r == route) {
                    continue;
                }
                let name = route.service();
                if !now.service(name).is_some_and(|s| service_sends(s, route)) {
                    p.master.push(vec![
                        "-M".to_string(),
                        format!("{name}/unix={name} unix - - {chroot} - - smtp -o {}", route.setting()),
                    ]);
                }
            }
            if maps_changed {
                let line = format!("{SENDER_MAPS} = {maps}");
                if entries.is_empty() {
                    p.early.push(line);
                } else {
                    p.late.push(line);
                }
            }
            let open = matches!(want.ipv6, Ipv6Use::From(_));
            for s in smtp_clients {
                let limited = s.setting("inet_protocols") == Some("ipv4");
                if open && limited {
                    p.open.push(vec![
                        "-P".to_string(),
                        "-X".to_string(),
                        format!("{}/unix/inet_protocols", s.name),
                    ]);
                } else if !open && !limited {
                    p.master.push(vec![
                        "-P".to_string(),
                        format!("{}/unix/inet_protocols=ipv4", s.name),
                    ]);
                }
            }
        }
        Ipv6Use::Untouched => {
            if maps_changed {
                p.early.push(format!("{SENDER_MAPS} = {maps}"));
            }
        }
        Ipv6Use::Off => {
            for s in smtp_clients {
                if s.setting("inet_protocols") != Some("ipv4") {
                    p.master.push(vec![
                        "-P".to_string(),
                        format!("{}/unix/inet_protocols=ipv4", s.name),
                    ]);
                }
            }
            if maps_changed {
                p.late.push(format!("{SENDER_MAPS} = {maps}"));
            }
            if now.bind6.is_some() {
                p.late.push("smtp_bind_address6 =".to_string());
            }
        }
    }
    p
}

fn undo_master(args: &[String], now: &Postfix) -> Option<Vec<String>> {
    let path = args.last()?.split('=').next()?;
    let mut parts = path.split('/');
    let (name, kind, setting) = (parts.next()?, parts.next()?, parts.next());
    let service = now
        .services
        .iter()
        .find(|s| s.name == name && s.kind == kind);
    let call = match (setting, service) {
        (None, Some(s)) => vec!["-M".to_string(), format!("{name}/{kind}={}", s.line)],
        (None, None) => vec!["-M".to_string(), "-X".to_string(), format!("{name}/{kind}")],
        (Some(setting), _) => match service.and_then(|s| s.setting(setting)) {
            Some(value) => vec!["-P".to_string(), format!("{name}/{kind}/{setting}={value}")],
            None => vec!["-P".to_string(), "-X".to_string(), format!("{name}/{kind}/{setting}")],
        },
    };
    Some(call)
}

fn undo_main_cf<'a>(
    names: impl Iterator<Item = &'a str>,
    explicit: &BTreeMap<String, String>,
) -> Vec<Vec<String>> {
    let mut set = vec!["-e".to_string()];
    let mut unset = vec!["-X".to_string()];
    for name in names {
        match explicit.get(name) {
            Some(value) => set.push(format!("{name} = {value}")),
            None => unset.push(name.to_string()),
        }
    }
    [set, unset]
        .into_iter()
        .filter(|call| call.len() > 1)
        .collect()
}

fn undo(plan: &Plan, now: &Postfix, explicit: &BTreeMap<String, String>) -> Vec<Vec<String>> {
    let mut calls: Vec<Vec<String>> = Vec::new();
    calls.extend(plan.open.iter().rev().filter_map(|args| undo_master(args, now)));
    calls.extend(undo_main_cf(plan.late.iter().map(|s| name_of(s)), explicit));
    calls.extend(plan.master.iter().rev().filter_map(|args| undo_master(args, now)));
    let first = plan
        .early
        .iter()
        .map(|s| name_of(s))
        .chain(plan.drop.iter().map(String::as_str));
    calls.extend(undo_main_cf(first, explicit));
    calls
}

async fn reload_postfix() {
    if let Err(e) = exec::run("systemctl", ["reload", "postfix"]).await {
        tracing::warn!(error = %e, "postfix reload failed");
    }
}

async fn postconf_owned(args: &[String]) -> AgentResult<String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    postconf(&args).await
}

async fn edit_main_cf(settings: &[String]) -> AgentResult<()> {
    let mut args = vec!["-e"];
    args.extend(settings.iter().map(String::as_str));
    postconf(&args).await.map(|_| ())
}

async fn check_and_reload() -> AgentResult<()> {
    exec::run("postfix", ["check"]).await?;
    reload_postfix().await;
    Ok(())
}

async fn run_plan(plan: &Plan) -> AgentResult<()> {
    if !plan.drop.is_empty() {
        let mut args = vec!["-X"];
        args.extend(plan.drop.iter().map(String::as_str));
        postconf(&args).await?;
    }
    if !plan.early.is_empty() {
        edit_main_cf(&plan.early).await?;
    }
    for args in &plan.master {
        postconf_owned(args).await?;
    }
    if !plan.drop.is_empty() || !plan.early.is_empty() || !plan.master.is_empty() {
        check_and_reload().await?;
    }
    if !plan.late.is_empty() {
        edit_main_cf(&plan.late).await?;
        check_and_reload().await?;
    }
    if !plan.open.is_empty() {
        for args in &plan.open {
            postconf_owned(args).await?;
        }
        check_and_reload().await?;
    }
    Ok(())
}

async fn main_cf_values(steps: &Plan) -> AgentResult<BTreeMap<String, String>> {
    let names: Vec<&str> = steps
        .early
        .iter()
        .chain(steps.late.iter())
        .map(|s| name_of(s))
        .chain(steps.drop.iter().map(String::as_str))
        .collect();
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut args = vec!["-n"];
    args.extend(names);
    Ok(parse_postconf(&postconf(&args).await?))
}

async fn converge(now: &Postfix, want: &Desired) -> AgentResult<bool> {
    let steps = plan(now, want);
    if steps.is_empty() {
        return Ok(false);
    }
    if matches!(want.ipv6, Ipv6Use::From(_) | Ipv6Use::ForcedOnly(_)) {
        if let (Some(table), Some((domain, route))) =
            (build_table(&want.entries), want.entries.iter().next())
        {
            let key = format!("@{domain}");
            let got = exec::run("postmap", ["-q", key.as_str(), table.as_str()]).await?;
            if got.stdout.trim() != format!("{}:", route.service()) {
                return Err(AgentError::Other(anyhow::anyhow!(
                    "Postfix does not read the per-domain table as written; nothing was changed"
                )));
            }
        }
    }
    let back = undo(&steps, now, &main_cf_values(&steps).await?);

    let result = async {
        run_plan(&steps).await?;
        let after = read_postfix().await?;
        if !plan(&after, want).is_empty() {
            return Err(AgentError::Other(anyhow::anyhow!(
                "Postfix did not take the new settings"
            )));
        }
        Ok(())
    }
    .await;
    if let Err(e) = &result {
        tracing::warn!(error = %e, "postfix change failed; putting back the settings it touched");
        for args in &back {
            if let Err(e) = postconf_owned(args).await {
                tracing::warn!(error = %e, ?args, "could not put a postfix setting back");
            }
        }
        reload_postfix().await;
    }
    result.map(|()| true)
}

fn mail_ipv6(postfix: Option<&Postfix>, facts: &Ipv6Facts) -> Option<String> {
    if postfix.is_some_and(|p| !allows_ipv6(&p.inet_protocols)) {
        return None;
    }
    if let Some(chosen) = facts.chosen() {
        return facts.on_interfaces.contains(&chosen).then_some(chosen);
    }
    if facts.published.is_some() {
        return facts.usable();
    }
    let pinned = postfix.and_then(|p| match p.sending() {
        Sending::Pinned(addr) => Some(addr),
        _ => p.forced_only().map(str::to_string),
    });
    match pinned {
        Some(addr) if facts.on_interfaces.contains(&addr) => Some(addr),
        _ => None,
    }
}

fn ipv6_missing_reason(postfix: Option<&Postfix>, facts: &Ipv6Facts, helo: &str) -> String {
    if let Some(p) = postfix.filter(|p| !allows_ipv6(&p.inet_protocols)) {
        return format!(
            "Postfix is limited to IPv4 (inet_protocols = {} in main.cf), so it neither sends nor receives over IPv6. \
             To change that: postconf -e 'inet_protocols = all' && systemctl restart postfix.",
            p.inet_protocols
        );
    }
    if let Some(chosen) = facts.chosen() {
        return format!(
            "The IPv6 address chosen under Settings > DNS & SSL > IPv6, {chosen}, is not an address of this server any more. Choose another one there."
        );
    }
    let host = facts.host.as_str();
    let named = host.contains('.') && host.parse::<std::net::IpAddr>().is_err();
    let own = facts.on_interfaces.iter().find(|a| !server_ip::is_ula(a));
    match (&facts.published, own) {
        (Some(p), _) => format!(
            "The panel hostname {host} has an AAAA record for {p}, which is not an address of this server."
        ),
        (None, Some(a)) if named => format!(
            "This server has the IPv6 address {a}, but outgoing mail does not use it: it is not chosen under Settings > DNS & SSL > IPv6, and the panel hostname {host} has no AAAA record for it. \
             To send mail over IPv6: choose {a} there, give {helo} an AAAA record for it (for a domain on this panel: switch IPv6 on for that domain under Domains), \
             and set the reverse DNS of {a} to {helo} at your hosting provider."
        ),
        (None, Some(a)) => format!(
            "This server has the IPv6 address {a}, but outgoing mail does not use it: it is not chosen under Settings > DNS & SSL > IPv6, and no panel hostname is set. \
             To send mail over IPv6: choose {a} there, and set a panel hostname that resolves to it (Settings > Panel hostname)."
        ),
        (None, None) => "This server has no public IPv6 address.".to_string(),
    }
}

fn mail_ipv4(postfix: Option<&Postfix>, facts: &Ipv4Facts) -> Option<String> {
    if facts.named.is_empty() {
        if let Some(Bind4::Ours(Some(addr))) = postfix.map(Postfix::bind4) {
            if facts.on_interface(&addr) {
                return Some(addr);
            }
        }
    }
    facts
        .address()
        .or_else(|| facts.interfaces.first().map(|(_, a)| a.clone()))
}

pub(crate) fn is_private_v4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .map(|ip| server_ip::is_private_v4(&ip))
        .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ipv4Source {
    AsPublished,
    Pin { default: String },
    CannotPin { default: String, why: String },
    Unknown,
}

fn ipv4_source(ipv4: Option<&str>, facts: &Ipv4Facts, leaves_by: Option<&str>) -> Ipv4Source {
    let Some(addr) = ipv4 else {
        return Ipv4Source::AsPublished;
    };
    if !facts.on_interface(addr) || is_private_v4(addr) {
        return Ipv4Source::AsPublished;
    }
    let Some(default) = facts.default_source.clone() else {
        return Ipv4Source::Unknown;
    };
    if default == addr || is_private_v4(&default) {
        return Ipv4Source::AsPublished;
    }
    match (facts.device_of(addr), leaves_by) {
        (Some(own), Some(dev)) if own == dev => Ipv4Source::Pin { default },
        (Some(own), Some(dev)) => Ipv4Source::CannotPin {
            default,
            why: format!(
                "connections from {addr} would leave through {dev}, not through {own}, the interface the address is on"
            ),
        },
        _ => Ipv4Source::CannotPin {
            default,
            why: format!("the route connections from {addr} would take could not be read"),
        },
    }
}

fn pin4_wanted(postfix: &Postfix, addrs: &MailAddrs) -> Pin4 {
    match (&addrs.source4, &addrs.ipv4) {
        (Ipv4Source::Pin { .. }, Some(addr)) if postfix.relayhost.is_empty() => {
            Pin4::To(addr.clone())
        }
        (Ipv4Source::Unknown, _) if addrs.pin4_gone().is_none() => Pin4::Keep,
        _ => Pin4::Off,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Trigger<'a> {
    Startup,
    Save { force: bool },
    DomainAdded(&'a str),
}

fn needs_check(candidate: bool, kept: bool, wants_ipv6: bool, trigger: Trigger) -> bool {
    candidate
        && match trigger {
            Trigger::Startup => !kept,
            Trigger::Save { force } => !(wants_ipv6 && (force || kept)),
            Trigger::DomainAdded(_) => false,
        }
}

fn use_ipv6(candidate: bool, kept: bool, wants_ipv6: bool, trigger: Trigger, ready: bool) -> bool {
    candidate
        && match trigger {
            Trigger::Startup => kept || ready,
            Trigger::Save { force } => ready || (wants_ipv6 && (force || kept)),
            Trigger::DomainAdded(_) => kept,
        }
}

pub(crate) struct MailAddrs {
    pub helo: String,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub facts: Ipv6Facts,
    pub facts4: Ipv4Facts,
    pub ipv6_missing: Option<String>,
    pub has_ipv4: bool,
    pub source4: Ipv4Source,
    pub bind4: Bind4,
    pub relayhost: String,
    pub sends_ipv6: bool,
    pub held: Vec<String>,
    pub ipv6_off: Vec<String>,
}

impl MailAddrs {
    pub(crate) fn pin4_gone(&self) -> Option<&str> {
        match &self.bind4 {
            Bind4::Ours(Some(at))
                if !self.facts4.interfaces.is_empty() && !self.facts4.on_interface(at) =>
            {
                Some(at.as_str())
            }
            _ => None,
        }
    }
}

fn helo_name(postfix: Option<&Postfix>, facts: &Ipv6Facts) -> String {
    match postfix.map(|p| p.myhostname.as_str()).filter(|h| !h.is_empty()) {
        Some(h) => h.to_string(),
        None => facts.host.clone(),
    }
}

fn addrs_from(
    postfix: Option<&Postfix>,
    facts: Ipv6Facts,
    facts4: Ipv4Facts,
    leaves_by: Option<&str>,
) -> MailAddrs {
    let helo = helo_name(postfix, &facts);
    let ipv6 = mail_ipv6(postfix, &facts);
    let ipv6_missing = match ipv6 {
        Some(_) => None,
        None => Some(ipv6_missing_reason(postfix, &facts, &helo)),
    };
    let ipv4 = mail_ipv4(postfix, &facts4);
    let source4 = ipv4_source(ipv4.as_deref(), &facts4, leaves_by);
    let sends_ipv6 = matches!(
        (postfix.map(Postfix::sending), &ipv6),
        (Some(Sending::Pinned(pinned)), Some(addr)) if pinned == *addr
    );
    let held = match postfix {
        Some(p) if sends_ipv6 => applied_holds(&p.sender_maps).into_iter().collect(),
        _ => Vec::new(),
    };
    MailAddrs {
        helo,
        ipv4,
        ipv6,
        facts,
        has_ipv4: facts4.connected(),
        facts4,
        ipv6_missing,
        source4,
        bind4: postfix.map(Postfix::bind4).unwrap_or(Bind4::Unset),
        relayhost: postfix.map(|p| p.relayhost.clone()).unwrap_or_default(),
        sends_ipv6,
        held,
        ipv6_off: Vec::new(),
    }
}

async fn gather_addrs(state: &AppState, postfix: Option<&Postfix>) -> MailAddrs {
    let facts = server_ip::ipv6_facts(&state.panel_db, &state.config.panel_host).await;
    let facts4 = server_ip::ipv4_facts(&state.config.panel_host).await;
    let ipv4 = mail_ipv4(postfix, &facts4);
    let leaves_by = match (ipv4_source(ipv4.as_deref(), &facts4, None), &ipv4) {
        (Ipv4Source::CannotPin { .. }, Some(addr)) => server_ip::route_dev_from(addr).await,
        _ => None,
    };
    let mut addrs = addrs_from(postfix, facts, facts4, leaves_by.as_deref());
    if !addrs.has_ipv4 && !addrs.facts4.interfaces.is_empty() {
        addrs.has_ipv4 = !server_ip::has_no_ipv4_route().await;
    }
    match crate::handlers::dns::zones_stored_off(state).await {
        Ok(off) => addrs.ipv6_off = off.into_iter().collect(),
        Err(e) => tracing::warn!(error = %e, "could not read which zones have IPv6 off"),
    }
    if addrs.ipv6.is_some() && addrs.has_ipv4 {
        if let Some(zone) = mail_check::helo_zone_switched_off(state, &addrs.helo).await {
            addrs.ipv6_missing = Some(format!(
                "IPv6 is off for {zone} under Domains, and the mail host name {} is in that zone: it has no AAAA record, so mail goes out over IPv4. Switch IPv6 on for {zone} to send over IPv6 again.",
                addrs.helo
            ));
            addrs.ipv6 = None;
            addrs.sends_ipv6 = false;
        }
    }
    addrs
}

pub(crate) async fn mail_addrs(state: &AppState) -> MailAddrs {
    let postfix = read_postfix().await.ok();
    gather_addrs(state, postfix.as_ref()).await
}

async fn domain_prefs(state: &AppState) -> AgentResult<Vec<DomainPref>> {
    let mut conn = mail_conn(state).await?;
    let rows: Vec<(String, String, u8)> = conn
        .query("SELECT name, ip_preference, ip_forced FROM virtual_domains ORDER BY name")
        .await?;
    Ok(rows
        .into_iter()
        .map(|(name, pref, forced)| DomainPref {
            name,
            preference: Preference::from_db(&pref),
            forced: forced != 0,
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn holds(
    postfix: &Postfix,
    domains: &[DomainPref],
    ipv6: &str,
    kept: bool,
    trigger: Trigger<'_>,
    dig: &Dig,
    off: &BTreeSet<String>,
) -> BTreeSet<String> {
    let added = match trigger {
        Trigger::DomainAdded(name) => Some(name),
        _ => None,
    };
    let names = domains_to_look_up(domains, added, off);
    let spf = match ipv6.parse::<std::net::IpAddr>() {
        Ok(ip) if !names.is_empty() => mail_check::spf_sweep(dig, &names, ip).await,
        _ => Vec::new(),
    };
    held_domains(domains, &spf, kept, &applied_holds(&postfix.sender_maps), added, off)
}

fn forced_domains(postfix: &Postfix, domains: Option<&[DomainPref]>) -> Vec<String> {
    match domains {
        Some(domains) => domains
            .iter()
            .filter(|d| d.forced_ipv6())
            .map(|d| d.name.clone())
            .collect(),
        None if postfix.forced_only().is_some() => applied_entries(&postfix.sender_maps)
            .into_iter()
            .filter(|(_, route)| *route == Route::Ipv6)
            .map(|(name, _)| name)
            .collect(),
        None => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn settle(
    state: &AppState,
    postfix: &Postfix,
    addrs: &MailAddrs,
    default: Option<Protocol>,
    domains: Option<&[DomainPref]>,
    trigger: Trigger<'_>,
    known_ready: Option<bool>,
    dig: &Dig,
) -> AgentResult<bool> {
    let default_after = default.unwrap_or_else(|| postfix.default_protocol());
    let applied = applied_entries(&postfix.sender_maps);
    let wants_ipv6 = default_after == Protocol::Ipv6
        || match domains {
            Some(domains) => domains.iter().any(|d| d.preference == Preference::Ipv6),
            None => applied.values().any(|route| *route == Route::Ipv6),
        };
    let candidate = addrs.ipv6.is_some();
    let kept = addrs.sends_ipv6;
    let forced = forced_domains(postfix, domains);
    let ready = match known_ready {
        Some(ready) => ready,
        None if domains.is_none() => false,
        None if needs_check(candidate, kept, wants_ipv6, trigger)
            || (candidate && !kept && !forced.is_empty()) =>
        {
            mail_check::ipv6_check_excusing(state, addrs, dig, &forced).await.ready
        }
        None => false,
    };
    let on = use_ipv6(candidate, kept, wants_ipv6, trigger, ready) || (candidate && !forced.is_empty());
    let server_wide_forced =
        default == Some(Protocol::Ipv6) && matches!(trigger, Trigger::Save { force: true });
    let forced_only = on
        && !ready
        && !kept
        && !forced.is_empty()
        && addrs.has_ipv4
        && !server_wide_forced;
    let ipv6 = match &addrs.ipv6 {
        Some(addr) if on && forced_only => Ipv6Use::ForcedOnly(addr.clone()),
        Some(addr) if on => Ipv6Use::From(addr.clone()),
        _ if !addrs.has_ipv4 => Ipv6Use::Untouched,
        _ => Ipv6Use::Off,
    };
    let entries = match (domains, &ipv6) {
        (None, _) => applied,
        (Some(domains), Ipv6Use::ForcedOnly(_)) => {
            let only: Vec<DomainPref> = domains.iter().filter(|d| d.forced_ipv6()).cloned().collect();
            routes(&only, &BTreeSet::new())
        }
        (Some(domains), Ipv6Use::From(addr)) if addrs.has_ipv4 => {
            let off: BTreeSet<String> = addrs.ipv6_off.iter().cloned().collect();
            let held = holds(postfix, domains, addr, kept, trigger, dig, &off).await;
            routes(domains, &held)
        }
        (Some(domains), _) => routes(domains, &BTreeSet::new()),
    };
    let want = Desired {
        preference: default,
        ipv6,
        entries,
        pin4: pin4_wanted(postfix, addrs),
    };
    converge(postfix, &want).await
}

async fn require_ipv6_ready(state: &AppState, addrs: &MailAddrs, dig: &Dig) -> AgentResult<()> {
    let check = mail_check::ipv6_check(state, addrs, dig).await;
    if check.ready {
        Ok(())
    } else {
        Err(AgentError::Conflict(mail_check::not_ready_message(&check)))
    }
}

async fn require_spf_allows(domain: &str, addrs: &MailAddrs, dig: &Dig) -> AgentResult<()> {
    let Some((v6, ip)) = addrs
        .ipv6
        .as_deref()
        .and_then(|v6| Some((v6, v6.parse::<std::net::IpAddr>().ok()?)))
    else {
        return Ok(());
    };
    if !addrs.has_ipv4 || !fit_for_main_cf(domain) {
        return Ok(());
    }
    if addrs.ipv6_off.iter().any(|zone| zone == domain) {
        return Err(AgentError::Conflict(format!(
            "IPv6 is off for {domain} (Domains > {domain} > IPv6), so its SPF record does not allow mail from {v6}. \
             Switch IPv6 on for {domain} first, or choose IPv6 with \"Use IPv6 anyway\"."
        )));
    }
    match mail_check::spf_check(dig, domain, ip).await.result {
        Spf::Pass | Spf::NoRecord | Spf::Unknown(_) => Ok(()),
        _ => Err(AgentError::Conflict(format!(
            "IPv6 is not ready for {domain}: its SPF record does not allow mail from {v6}. \
             Run the DNS check of {domain} for the record to publish."
        ))),
    }
}

fn routed_as_chosen(domain: &DomainPref, applied: Option<Route>) -> bool {
    match (domain.preference.protocol(), applied) {
        (_, Some(Route::Ipv4Only)) => !domain.forced_ipv6(),
        (None, None) => true,
        (Some(chosen), Some(route)) => route == Route::first(chosen),
        _ => false,
    }
}

fn ipv4_notes(addrs: &MailAddrs) -> Vec<String> {
    let mut notes = Vec::new();
    let (Some(v4), true) = (addrs.ipv4.as_deref(), addrs.relayhost.is_empty()) else {
        return notes;
    };
    if let Bind4::ByHand(set) = &addrs.bind4 {
        if set != v4 && !is_private_v4(set) {
            notes.push(format!(
                "Postfix is set by hand to send IPv4 mail from {set} (smtp_bind_address in main.cf), but A and SPF records publish {v4}, so receivers see that mail fail SPF. \
                 The panel does not change a setting made by hand. Point the panel hostname at {set}, or remove the setting (postconf -X smtp_bind_address) and save here again."
            ));
        }
        return notes;
    }
    if let Some(gone) = addrs.pin4_gone() {
        notes.push(format!(
            "Postfix is still set to send IPv4 mail from {gone}, which is no longer an address of this server. \
             Until that is released, mail sent over IPv4 can stay in the queue. Save this setting to release it."
        ));
        return notes;
    }
    match &addrs.source4 {
        Ipv4Source::Pin { default } => notes.push(match &addrs.bind4 {
            Bind4::Ours(Some(at)) if at == v4 => format!(
                "This server has more than one public IPv4 address and would send from {default} by itself. Postfix is set to send from {v4}, the address A and SPF records publish."
            ),
            _ => format!(
                "This server would send IPv4 mail from {default}, but A and SPF records publish {v4}. Save this setting to make Postfix send from {v4}."
            ),
        }),
        Ipv4Source::CannotPin { default, why } => notes.push(format!(
            "This server sends IPv4 mail from {default}, but A and SPF records publish {v4}, so receivers see that mail fail SPF. \
             Postfix was not set to send from {v4}: {why}. Point the panel hostname at {default}, then run Reconcile on each domain."
        )),
        Ipv4Source::AsPublished | Ipv4Source::Unknown => {}
    }
    notes
}

fn notes(postfix: &Postfix, addrs: &MailAddrs, domains: &[DomainPref]) -> Vec<String> {
    let mut notes = Vec::new();
    let default = postfix.default_protocol();
    let wants_ipv6 = default == Protocol::Ipv6
        || domains.iter().any(|d| d.preference == Preference::Ipv6);
    let v4 = addrs.ipv4.as_deref().unwrap_or("its IPv4 address");

    match (&addrs.ipv6, postfix.sending()) {
        (Some(a), Sending::Pinned(pinned)) if pinned == *a => {
            notes.push(match postfix.preference.as_str() {
                "ipv6" => format!("Postfix tries IPv6 first, from {a}, and falls back to IPv4 ({v4})."),
                "ipv4" => format!("Postfix tries IPv4 first, from {v4}, and falls back to IPv6 ({a})."),
                _ => format!("Postfix sends over IPv4 ({v4}) and IPv6 ({a})."),
            });
            if addrs.facts.published.is_none() && addrs.facts.chosen().is_none() {
                notes.push(format!(
                    "The panel hostname {} no longer has an AAAA record for {a}. Run the check before receivers start refusing mail sent over IPv6.",
                    addrs.facts.host
                ));
            }
            let applied = applied_entries(&postfix.sender_maps);
            let mut stale: Vec<String> = domains
                .iter()
                .filter(|d| fit_for_main_cf(&d.name))
                .filter(|d| !routed_as_chosen(d, applied.get(&d.name).copied()))
                .map(|d| d.name.clone())
                .collect();
            stale.sort();
            if !stale.is_empty() {
                notes.push(format!(
                    "Postfix does not route {} as chosen yet. Save the choice again.",
                    stale.join(", ")
                ));
            }
            let (off, held): (Vec<String>, Vec<String>) = domains
                .iter()
                .filter(|d| applied.get(&d.name) == Some(&Route::Ipv4Only) && !d.forced_ipv6())
                .map(|d| d.name.clone())
                .partition(|name| addrs.ipv6_off.contains(name));
            if !off.is_empty() {
                let (that, its) = if off.len() == 1 {
                    ("that domain", "its")
                } else {
                    ("those domains", "their")
                };
                notes.push(format!(
                    "Mail from {} goes out over IPv4 only, because IPv6 is off for {that} under Domains. Switch it on there to send {its} mail over IPv6 too.",
                    mail_check::join_names(&off)
                ));
            }
            if !held.is_empty() {
                let (its, that) = if held.len() == 1 {
                    ("its", "that domain")
                } else {
                    ("their", "those domains")
                };
                notes.push(format!(
                    "Mail from {} goes out over IPv4 only: when Postfix was last set up, {its} SPF record did not allow mail from {a}, or could not be looked up. \
                     Run the DNS check of {that} for the record to publish, then save this setting again. A domain set to IPv6 with \"Use IPv6 anyway\" is not held back.",
                    mail_check::join_names(&held)
                ));
            }
        }
        (Some(a), Sending::Ipv4Only) if postfix.forced_only() == Some(a.as_str()) => {
            let mut forced: Vec<String> = domains
                .iter()
                .filter(|d| d.forced_ipv6())
                .map(|d| d.name.clone())
                .collect();
            forced.sort();
            notes.push(format!(
                "Only {} sends over IPv6 ({a}), as set with \"Use IPv6 anyway\". Every other domain uses IPv4 only until the IPv6 check passes: run the check, fix what it reports, then save this setting again.",
                mail_check::join_names(&forced)
            ));
        }
        (Some(a), Sending::Ipv4Only) => {
            notes.push(format!(
                "Outgoing mail uses IPv4 only. IPv6 ({a}) is switched on once its check passes: run the check, fix what it reports, then save this setting again."
            ));
            if wants_ipv6 {
                notes.push("Until then, mail set to IPv6 goes out over IPv4.".to_string());
            }
        }
        (Some(a), _) => notes.push(format!(
            "Postfix is not set up for the IPv6 address {a} yet. Save this setting to apply it."
        )),
        (None, sending) => {
            let reason = addrs.ipv6_missing.clone().unwrap_or_default();
            notes.push(match sending {
                Sending::Ipv4Only => format!("Outgoing mail uses IPv4 only. {reason}"),
                _ if !addrs.has_ipv4 => format!(
                    "{reason} It has no IPv4 address either, so Postfix is left to send over IPv6 as it is."
                ),
                _ => format!("{reason} Postfix can still send over IPv6 from an address nothing vouches for; save this setting to stop that."),
            });
            if wants_ipv6 {
                notes.push(
                    "IPv6 is chosen, but mail goes out over IPv4 until this server can send over IPv6."
                        .to_string(),
                );
            }
        }
    }
    notes.extend(ipv4_notes(addrs));
    if !matches!(postfix.preference.as_str(), "ipv4" | "ipv6") {
        notes.push(format!(
            "Postfix is set by hand to try IPv4 and IPv6 in no fixed order (smtp_address_preference = {}). Saving a choice here replaces that.",
            if postfix.preference.is_empty() { "any" } else { postfix.preference.as_str() }
        ));
    }
    if !postfix.relayhost.is_empty() {
        notes.push(format!(
            "Outgoing mail is handed to {} (relayhost in Postfix). This setting only decides how this server connects to it.",
            postfix.relayhost
        ));
    }
    notes
}

fn build_settings(postfix: &Postfix, addrs: &MailAddrs, prefs: &[DomainPref]) -> MailIpSettings {
    let default_protocol = postfix.default_protocol();
    let sending = postfix.sending();
    let applied = applied_entries(&postfix.sender_maps);
    let mut domains: Vec<MailIpDomain> = prefs
        .iter()
        .map(|d| MailIpDomain {
            name: d.name.clone(),
            preference: d.preference,
            effective: match sending {
                Sending::Ipv4Only if postfix.forced_only().is_some() => match applied.get(&d.name) {
                    Some(Route::Ipv6) => Protocol::Ipv6,
                    _ => Protocol::Ipv4,
                },
                Sending::Ipv4Only => Protocol::Ipv4,
                _ => applied
                    .get(&d.name)
                    .map(|route| route.protocol())
                    .unwrap_or(default_protocol),
            },
        })
        .collect();
    domains.sort_by(|a, b| a.name.cmp(&b.name));
    MailIpSettings {
        default_protocol,
        server_ipv4: addrs.ipv4.clone(),
        server_ipv6: addrs.ipv6.clone(),
        domains,
        notes: notes(postfix, addrs, prefs),
        ipv6_active: sending != Sending::Ipv4Only || postfix.forced_only().is_some(),
    }
}

async fn current_settings(state: &AppState) -> AgentResult<MailIpSettings> {
    let postfix = read_postfix().await?;
    let prefs = domain_prefs(state).await?;
    let addrs = gather_addrs(state, Some(&postfix)).await;
    Ok(build_settings(&postfix, &addrs, &prefs))
}

pub async fn get_settings(State(state): State<AppState>) -> AgentResult<Json<MailIpSettings>> {
    current_settings(&state).await.map(Json)
}

fn force_flag(body: &serde_json::Value) -> bool {
    body.get("force").and_then(|v| v.as_bool()).unwrap_or(false)
}

pub async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> AgentResult<Json<MailIpSettings>> {
    let protocol = body
        .get("default_protocol")
        .and_then(|v| v.as_str())
        .and_then(Protocol::parse)
        .ok_or_else(|| AgentError::Invalid("default_protocol must be ipv4 or ipv6".into()))?;
    let force = force_flag(&body);

    let _guard = APPLY_LOCK.lock().await;
    let postfix = read_postfix().await?;
    let prefs = domain_prefs(&state).await?;
    let addrs = gather_addrs(&state, Some(&postfix)).await;
    let dig = Dig::default();
    let known_ready = if protocol == Protocol::Ipv6 && !force {
        require_ipv6_ready(&state, &addrs, &dig).await?;
        Some(true)
    } else {
        None
    };
    settle(
        &state,
        &postfix,
        &addrs,
        Some(protocol),
        Some(&prefs),
        Trigger::Save { force },
        known_ready,
        &dig,
    )
    .await?;
    current_settings(&state).await.map(Json)
}

pub async fn put_domain_preference(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> AgentResult<Json<MailIpDomain>> {
    const STORE: &str = "UPDATE virtual_domains SET ip_preference = ?, ip_forced = ? WHERE name = ?";
    let name = name.trim().trim_end_matches('.').to_lowercase();
    let preference = body
        .get("preference")
        .and_then(|v| v.as_str())
        .and_then(Preference::parse)
        .ok_or_else(|| AgentError::Invalid("preference must be default, ipv4 or ipv6".into()))?;
    let force = force_flag(&body);
    let forced = force && preference == Preference::Ipv6;

    let _guard = APPLY_LOCK.lock().await;
    let mut conn = mail_conn(&state).await?;
    let previous: Option<(String, u8)> = conn
        .exec_first(
            "SELECT ip_preference, ip_forced FROM virtual_domains WHERE name = ?",
            (&name,),
        )
        .await?;
    let Some(previous) = previous else {
        return Err(AgentError::NotFound);
    };
    let postfix = read_postfix().await?;
    let mut prefs = domain_prefs(&state).await?;
    let addrs = gather_addrs(&state, Some(&postfix)).await;
    let dig = Dig::default();
    let known_ready = if preference == Preference::Ipv6 && !force {
        require_ipv6_ready(&state, &addrs, &dig).await?;
        require_spf_allows(&name, &addrs, &dig).await?;
        Some(true)
    } else {
        None
    };
    for domain in prefs.iter_mut().filter(|d| d.name == name) {
        domain.preference = preference;
        domain.forced = forced;
    }
    conn.exec_drop(STORE, (preference.as_str(), u8::from(forced), &name))
        .await?;
    let settled = settle(
        &state,
        &postfix,
        &addrs,
        None,
        Some(&prefs),
        Trigger::Save { force },
        known_ready,
        &dig,
    )
    .await;
    if let Err(e) = settled {
        let _ = conn.exec_drop(STORE, (&previous.0, previous.1, &name)).await;
        return Err(e);
    }
    drop(conn);
    current_settings(&state)
        .await?
        .domains
        .into_iter()
        .find(|d| d.name == name)
        .map(Json)
        .ok_or(AgentError::NotFound)
}

pub(crate) async fn domain_added(state: &AppState, name: &str) -> Option<String> {
    let _guard = APPLY_LOCK.lock().await;
    let postfix = read_postfix().await.ok()?;
    if !matches!(postfix.sending(), Sending::Pinned(_)) {
        return None;
    }
    let domains = domain_prefs(state).await.ok()?;
    let addrs = gather_addrs(state, Some(&postfix)).await;
    let v6 = addrs.ipv6.clone().filter(|_| addrs.sends_ipv6)?;
    let dig = Dig::default();
    let settled = settle(
        state,
        &postfix,
        &addrs,
        None,
        Some(&domains),
        Trigger::DomainAdded(name),
        None,
        &dig,
    )
    .await;
    if let Err(e) = settled {
        tracing::warn!(domain = %name, error = %e, "mail routing not rebuilt for the new mail domain");
        return None;
    }
    let after = read_postfix().await.ok()?;
    if addrs.ipv6_off.iter().any(|zone| zone == name) {
        return applied_holds(&after.sender_maps).contains(name).then(|| {
            format!(
                "Mail from {name} goes out over IPv4 only: IPv6 is off for {name} (Domains > {name} > IPv6). Switch it on there to send its mail over IPv6 too."
            )
        });
    }
    applied_holds(&after.sender_maps).contains(name).then(|| {
        format!(
            "Mail from {name} goes out over IPv4 only for now: its SPF record does not allow mail from {v6} yet, or could not be looked up. \
             Once it does (Mailboxes > the domain's DNS check shows the record), save the outgoing mail setting again under Settings > Mail."
        )
    })
}

const IPV6_WAIT_TRIES: u32 = 6;
const IPV6_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

fn used_ipv6(postfix: &Postfix) -> Option<String> {
    match postfix.sending() {
        Sending::Pinned(addr) => Some(addr),
        _ => postfix.forced_only().map(str::to_string),
    }
}

async fn settled_ipv6s(postfix: &Postfix) -> Option<Vec<String>> {
    let used = used_ipv6(postfix);
    let mut found = server_ip::read_ipv6s_on_interfaces().await;
    for _ in 0..IPV6_WAIT_TRIES {
        let here = |addrs: &Vec<String>| used.as_ref().is_none_or(|addr| addrs.contains(addr));
        if found.as_ref().is_some_and(here) {
            break;
        }
        tokio::time::sleep(IPV6_WAIT).await;
        found = server_ip::read_ipv6s_on_interfaces().await;
    }
    found
}

pub async fn ensure_at_startup(state: AppState) {
    let Ok(postfix) = read_postfix().await else {
        return;
    };
    for attempt in 0..6 {
        match domain_prefs(&state).await {
            Ok(_) => break,
            Err(e) if attempt == 5 => {
                tracing::warn!(error = %e, "mail domains not readable; per-domain mail routing left as it is");
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_secs(10)).await,
        }
    }

    if settled_ipv6s(&postfix).await.is_none() {
        tracing::warn!("this server's IPv6 addresses could not be read; mail routing left as it is");
        return;
    }

    let _guard = APPLY_LOCK.lock().await;
    let Ok(postfix) = read_postfix().await else {
        return;
    };
    let prefs = domain_prefs(&state).await.ok();
    let addrs = gather_addrs(&state, Some(&postfix)).await;
    let dig = Dig::default();
    let settled = settle(
        &state,
        &postfix,
        &addrs,
        None,
        prefs.as_deref(),
        Trigger::Startup,
        None,
        &dig,
    )
    .await;
    match settled {
        Ok(false) => crate::notify::mail_settings_applied(&state.panel_db),
        Ok(true) => {
            let after = read_postfix().await.ok();
            crate::notify::mail_settings_applied(&state.panel_db);
            match after.as_ref().map(Postfix::sending) {
                Some(Sending::Pinned(addr)) => {
                    crate::notify::mail_ipv6_back(&state.panel_db);
                    tracing::info!(%addr, "postfix: outgoing mail may use IPv6, from this address only")
                }
                Some(Sending::Ipv4Only) => {
                    if let Sending::Pinned(before) = postfix.sending() {
                        crate::notify::mail_ipv6_dropped(&state.panel_db, &before.to_string());
                    }
                    tracing::info!("postfix: outgoing mail limited to IPv4")
                }
                _ => tracing::info!("postfix: outgoing mail limited to IPv4"),
            }
            if let Some(Bind4::Ours(Some(addr))) = after.as_ref().map(Postfix::bind4) {
                tracing::info!(%addr, "postfix: IPv4 mail is sent from this address, the one DNS records publish");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not bring postfix in line with the mail IP settings");
            crate::notify::mail_settings_failed(&state.panel_db, &e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4: &str = "198.51.100.127";
    const V4B: &str = "203.0.113.9";
    const V6: &str = "2001:db8:1::1";

    const MASTER: &str = "\
smtp       inet  n       -       y       -       -       smtpd
pickup     unix  n       -       y       60      1       pickup
qmgr       unix  n       -       n       300     1       qmgr
smtp       unix  -       -       y       -       -       smtp
relay      unix  -       -       y       -       -       smtp -o syslog_name=postfix/$service_name
lmtp       unix  -       -       y       -       -       lmtp
maildrop   unix  -       n       n       -       -       pipe flags=DRXhu user=vmail argv=/usr/bin/maildrop -d ${recipient}
submission inet  n       -       y       -       -       smtpd -o syslog_name=postfix/submission -o smtpd_tls_security_level=encrypt -o {smtpd_relay_restrictions=permit_sasl_authenticated, reject}
";

    fn main_cf(preference: &str, bind6: &str, maps: &str) -> String {
        format!(
            "smtp_address_preference = {preference}\ninet_protocols = all\nsmtp_bind_address6 = {bind6}\n\
             smtp_bind_address =\nsender_dependent_default_transport_maps = {maps}\nrelayhost = \n\
             config_directory = /etc/postfix\n"
        )
    }

    fn legacy() -> Postfix {
        postfix_from(&main_cf("ipv4", "", ""), "panel.example.com\n", Some("no\n"), MASTER)
    }

    fn pinned4(mut p: Postfix, addr: &str) -> Postfix {
        p.bind4_raw = format!("${BIND4_PIN}");
        p.bind4_pin = Some(addr.to_string());
        p
    }

    fn by_hand(mut p: Postfix, value: &str) -> Postfix {
        p.bind4_raw = value.to_string();
        p
    }

    fn sending_v6(preference: &str, maps: &str) -> Postfix {
        postfix_from(&main_cf(preference, V6, maps), "panel.example.com", Some("yes"), MASTER)
    }

    fn set_main(p: &mut Postfix, setting: &str) {
        let (k, v) = setting.split_once('=').unwrap();
        let (k, v) = (k.trim(), v.trim());
        match k {
            "smtp_address_preference" => p.preference = v.to_string(),
            "smtp_bind_address6" => p.bind6 = server_ip::parse_ipv6(v),
            "smtp_bind_address_enforce" => p.bind_enforce = Some(v.to_string()),
            SENDER_MAPS => p.sender_maps = v.to_string(),
            BIND4 => p.bind4_raw = v.to_string(),
            BIND4_PIN => p.bind4_pin = server_ip::parse_ipv4(v),
            other => panic!("unexpected main.cf setting {other}"),
        }
    }

    fn unset_main(p: &mut Postfix, name: &str) {
        match name {
            "smtp_bind_address6" => p.bind6 = None,
            "smtp_bind_address_enforce" => p.bind_enforce = Some("no".to_string()),
            SENDER_MAPS => p.sender_maps.clear(),
            BIND4 => p.bind4_raw.clear(),
            BIND4_PIN => {
                p.bind4_pin = None;
                p.pin_left_over = false;
            }
            other => panic!("unexpected main.cf parameter {other}"),
        }
    }

    fn edit_master(p: &mut Postfix, args: &[String]) {
        fn target<'a>(p: &'a mut Postfix, path: &str) -> (&'a mut Service, String) {
            let mut it = path.split('/');
            let (name, kind, param) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
            let s = p.services.iter_mut().find(|s| s.name == name && s.kind == kind).unwrap();
            (s, param.to_string())
        }
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["-M", "-X", what] => {
                let (name, kind) = what.split_once('/').unwrap();
                p.services.retain(|s| !(s.name == name && s.kind == kind));
            }
            ["-M", entry] => {
                let (_, line) = entry.split_once('=').unwrap();
                let new = parse_master(line).remove(0);
                p.services.retain(|s| !(s.name == new.name && s.kind == new.kind));
                p.services.push(new);
            }
            ["-P", "-X", what] => {
                let (s, param) = target(p, what);
                s.overrides.retain(|(k, _)| *k != param);
            }
            ["-P", what] => {
                let (path, value) = what.split_once('=').unwrap();
                let (s, param) = target(p, path);
                s.overrides.retain(|(k, _)| *k != param);
                s.overrides.push((param, value.to_string()));
            }
            other => panic!("unexpected postconf call {other:?}"),
        }
    }

    fn after(now: &Postfix, plan: &Plan) -> Postfix {
        let mut p = now.clone();
        plan.drop.iter().for_each(|name| unset_main(&mut p, name));
        plan.early.iter().for_each(|s| set_main(&mut p, s));
        plan.master.iter().for_each(|args| edit_master(&mut p, args));
        plan.late.iter().for_each(|s| set_main(&mut p, s));
        plan.open.iter().for_each(|args| edit_master(&mut p, args));
        p
    }

    fn undone(mut p: Postfix, calls: &[Vec<String>]) -> Postfix {
        for call in calls {
            match call[0].as_str() {
                "-e" => call[1..].iter().for_each(|s| set_main(&mut p, s)),
                "-X" => call[1..].iter().for_each(|name| unset_main(&mut p, name)),
                _ => edit_master(&mut p, call),
            }
        }
        p
    }

    type ServiceShape = (String, String, Vec<(String, String)>);

    fn shape(p: &Postfix) -> (Postfix, Vec<ServiceShape>) {
        let mut services: Vec<_> = p
            .services
            .iter()
            .map(|s| {
                let mut o = s.overrides.clone();
                o.sort();
                (s.name.clone(), s.kind.clone(), o)
            })
            .collect();
        services.sort();
        let mut rest = p.clone();
        rest.services.clear();
        (rest, services)
    }

    fn explicit(p: &Postfix, names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .filter_map(|name| {
                let value = match *name {
                    "smtp_address_preference" => p.preference.clone(),
                    "smtp_bind_address6" => p.bind6.clone().unwrap_or_default(),
                    SENDER_MAPS => p.sender_maps.clone(),
                    BIND4 if !p.bind4_raw.is_empty() => p.bind4_raw.clone(),
                    BIND4_PIN if p.bind4_pin.is_some() => p.bind4_pin.clone().unwrap(),
                    _ => return None,
                };
                Some((name.to_string(), value))
            })
            .collect()
    }

    fn strs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn entries(list: &[(&str, Route)]) -> BTreeMap<String, Route> {
        list.iter().map(|(d, r)| (d.to_string(), *r)).collect()
    }

    fn want(preference: Option<Protocol>, ipv6: Ipv6Use, entries: BTreeMap<String, Route>) -> Desired {
        Desired { preference, ipv6, entries, pin4: Pin4::Off }
    }

    fn off() -> Desired {
        want(None, Ipv6Use::Off, BTreeMap::new())
    }

    fn pref(name: &str, preference: Preference) -> DomainPref {
        DomainPref { name: name.to_string(), preference, forced: false }
    }

    fn forced(name: &str) -> DomainPref {
        DomainPref { name: name.to_string(), preference: Preference::Ipv6, forced: true }
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn facts(published: Option<&str>, on: &[&str]) -> Ipv6Facts {
        Ipv6Facts {
            host: "panel.example.com".into(),
            published: published.map(str::to_string),
            on_interfaces: on.iter().map(|s| s.to_string()).collect(),
            setting: String::new(),
        }
    }

    fn chosen(published: Option<&str>, on: &[&str], setting: &str) -> Ipv6Facts {
        Ipv6Facts { setting: setting.to_string(), ..facts(published, on) }
    }

    fn facts4(named: &[&str], interfaces: &[(&str, &str)]) -> Ipv4Facts {
        Ipv4Facts {
            host: "panel.example.com".into(),
            named: strs(named),
            interfaces: interfaces
                .iter()
                .map(|(dev, ip)| (dev.to_string(), ip.to_string()))
                .collect(),
            default_source: interfaces.first().map(|(_, ip)| ip.to_string()),
        }
    }

    fn one_v4() -> Ipv4Facts {
        facts4(&[V4], &[("eth0", V4)])
    }

    fn two_v4() -> Ipv4Facts {
        facts4(&[V4B], &[("eth0", V4), ("eth0", V4B)])
    }

    fn addrs(postfix: &Postfix, f: Ipv6Facts) -> MailAddrs {
        addrs_from(Some(postfix), f, one_v4(), None)
    }

    #[test]
    fn postconf_and_master_cf_are_read() {
        let p = postfix_from(
            &main_cf("ipv6", "[2001:DB8:1::1]", "inline:{@example.com=smtp-ipv4:}"),
            "Panel.Example.com\n",
            None,
            MASTER,
        );
        assert_eq!(p.preference, "ipv6");
        assert_eq!(p.default_protocol(), Protocol::Ipv6);
        assert_eq!(p.bind6.as_deref(), Some(V6));
        assert_eq!(p.bind_enforce, None);
        assert_eq!(p.myhostname, "panel.example.com");
        assert_eq!(p.relayhost, "");
        assert_eq!(p.sender_maps, "inline:{@example.com=smtp-ipv4:}");
        assert_eq!(p.sending(), Sending::Pinned(V6.into()));
        assert_eq!(p.bind4(), Bind4::Unset);

        let smtp = p.service("smtp").unwrap();
        assert_eq!((smtp.kind.as_str(), smtp.chroot.as_str(), smtp.command.as_str()), ("unix", "y", "smtp"));
        assert!(smtp.overrides.is_empty());
        assert_eq!(p.service("relay").unwrap().setting("syslog_name"), Some("postfix/$service_name"));
        assert_eq!(
            p.service("relay").unwrap().line,
            "relay      unix  -       -       y       -       -       smtp -o syslog_name=postfix/$service_name"
        );
        let submission = p.services.iter().find(|s| s.name == "submission").unwrap();
        assert_eq!(submission.setting("smtpd_tls_security_level"), Some("encrypt"));
        assert_eq!(
            submission.setting("smtpd_relay_restrictions"),
            Some("permit_sasl_authenticated, reject")
        );
        assert!(p.service("smtp-ipv6").is_none());

        let written = parse_master(
            "smtp unix - - y - - smtp -o { smtp_helo_name = a b } -oinet_protocols=ipv4 -o smtp_address_preference=ipv6\n",
        );
        assert_eq!(written[0].setting("smtp_helo_name"), Some("a b"));
        assert_eq!(written[0].setting("inet_protocols"), Some("ipv4"));
        assert_eq!(written[0].setting("smtp_address_preference"), Some("ipv6"));
    }

    #[test]
    fn the_ipv4_address_postfix_sends_from_is_this_modules_or_the_operators() {
        let read = |bind4: &str, pin: &str| {
            let main = format!(
                "{}smtp_bind_address = {bind4}\n{pin}",
                main_cf("ipv4", "", "")
            );
            postfix_from(&main, "panel.example.com", Some("no"), MASTER)
        };
        assert_eq!(read("", "").bind4(), Bind4::Unset);
        let ours = read("$vps_panel_smtp_bind_address", "vps_panel_smtp_bind_address = 203.0.113.9\n");
        assert_eq!(ours.bind4(), Bind4::Ours(Some(V4B.into())));
        assert_eq!(read("${vps_panel_smtp_bind_address}", "vps_panel_smtp_bind_address = 203.0.113.9\n").bind4(), ours.bind4());
        assert_eq!(read("$vps_panel_smtp_bind_address", "").bind4(), Bind4::Ours(None));
        assert_eq!(read("203.0.113.9", "").bind4(), Bind4::ByHand(V4B.into()));
        assert_eq!(read("[203.0.113.9]", "").bind4(), Bind4::ByHand(V4B.into()));
        assert_eq!(read("$some_other_parameter", "").bind4(), Bind4::ByHand("$some_other_parameter".into()));
        let theirs = read("203.0.113.9", "vps_panel_smtp_bind_address = 198.51.100.127\n");
        assert_eq!(theirs.bind4(), Bind4::ByHand(V4B.into()));
        assert_eq!(theirs.bind4_pin, None);

        let main_cf_text = "# vps_panel_smtp_bind_address = 1.2.3.4\nmyhostname = a\n\
                            smtp_bind_address = 203.0.113.9\n  vps_panel_smtp_bind_address = x\n";
        assert!(!main_cf_defines(main_cf_text, BIND4_PIN));
        assert!(main_cf_defines(main_cf_text, "smtp_bind_address"));
        assert!(main_cf_defines("vps_panel_smtp_bind_address=203.0.113.9\n", BIND4_PIN));
    }

    #[test]
    fn what_postfix_sends_over_follows_from_its_settings() {
        assert_eq!(legacy().sending(), Sending::Unpinned);
        assert_eq!(legacy().default_protocol(), Protocol::Ipv4);
        let mut p = legacy();
        p.bind6 = Some(V6.into());
        assert_eq!(p.sending(), Sending::Pinned(V6.into()));
        p.inet_protocols = "ipv4".into();
        assert_eq!(p.sending(), Sending::Ipv4Only);
        let mut p = legacy();
        p.services.iter_mut().find(|s| s.name == "smtp" && s.kind == "unix").unwrap()
            .overrides.push(("inet_protocols".into(), "ipv4".into()));
        assert_eq!(p.sending(), Sending::Ipv4Only);
        let mut p = legacy();
        p.preference = "any".into();
        assert_eq!(p.default_protocol(), Protocol::Ipv4);
        assert!(allows_ipv6("all") && allows_ipv6("ipv4, ipv6") && !allows_ipv6("ipv4") && !allows_ipv6(""));
    }

    #[test]
    fn the_per_domain_table_round_trips_and_leaves_other_tables_alone() {
        let e = entries(&[
            ("b.example", Route::Ipv4),
            ("a.example", Route::Ipv6),
            ("c.example", Route::Ipv4Only),
        ]);
        let table = build_table(&e).unwrap();
        assert_eq!(
            table,
            "inline:{@a.example=smtp-ipv6:,@b.example=smtp-ipv4:,@c.example=smtp-ipv4only:}"
        );
        assert_eq!(parse_table(&table), Some(e.clone()));
        assert_eq!(build_table(&BTreeMap::new()), None);
        assert_eq!(applied_holds(&table), names(&["c.example"]));
        assert_eq!(Route::Ipv4Only.protocol(), Protocol::Ipv4);
        assert_eq!(Route::Ipv4.protocol(), Protocol::Ipv4);
        assert_eq!(Route::Ipv6.protocol(), Protocol::Ipv6);

        assert_eq!(parse_table("hash:/etc/postfix/sender_transport"), None);
        assert_eq!(parse_table("inline:{@x.example=relay:[smtp.example.net]:587}"), None);
        assert_eq!(parse_table("inline:{ { @x.example = smtp-ipv6: } }"), None);
        assert_eq!(parse_table("inline:{@x.example=smtp-ipv4only-old:}"), None);

        let theirs = "hash:/etc/postfix/sender_transport, inline:{ {@x.example = relay:[mx.example.net]} }";
        assert_eq!(
            split_tables(theirs),
            vec!["hash:/etc/postfix/sender_transport", "inline:{ {@x.example = relay:[mx.example.net]} }"]
        );
        let merged = sender_maps_value(theirs, &e);
        assert_eq!(merged, format!("{theirs}, {table}"));
        assert_eq!(applied_entries(&merged), e);
        let one = entries(&[("a.example", Route::Ipv4)]);
        assert_eq!(
            sender_maps_value(&merged, &one),
            format!("{theirs}, inline:{{@a.example=smtp-ipv4:}}")
        );
        assert_eq!(sender_maps_value(&merged, &BTreeMap::new()), theirs);
        assert_eq!(sender_maps_value("", &BTreeMap::new()), "");
    }

    #[test]
    fn only_plain_domain_names_reach_main_cf() {
        let domains = vec![
            pref("example.com", Preference::Ipv6),
            pref("follows.example", Preference::Default),
            pref("bad name}, x", Preference::Ipv6),
            pref("UPPER.example", Preference::Ipv4),
        ];
        assert_eq!(
            routes(&domains, &BTreeSet::new()),
            entries(&[("example.com", Route::Ipv6)])
        );
        let all_held = names(&["example.com", "follows.example", "bad name}, x", "UPPER.example"]);
        assert_eq!(
            routes(&domains, &all_held),
            entries(&[("example.com", Route::Ipv4Only), ("follows.example", Route::Ipv4Only)])
        );
        assert_eq!(domains_to_look_up(&domains, None, &BTreeSet::new()), strs(&["example.com", "follows.example"]));
        assert_eq!(Preference::from_db(" ipv6 "), Preference::Ipv6);
        assert_eq!(Preference::from_db("nonsense"), Preference::Default);
    }

    #[test]
    fn a_domain_is_held_to_ipv4_while_its_spf_record_does_not_allow_the_ipv6_address() {
        let domains = vec![
            pref("covers.example", Preference::Default),
            pref("lacks.example", Preference::Default),
            pref("soft.example", Preference::Ipv6),
            pref("none.example", Preference::Ipv4),
            pref("broken.example", Preference::Default),
        ];
        let spf = vec![
            ("covers.example".to_string(), Spf::Pass),
            ("lacks.example".to_string(), Spf::Fail),
            ("soft.example".to_string(), Spf::SoftFail),
            ("none.example".to_string(), Spf::NoRecord),
            ("broken.example".to_string(), Spf::Broken("it needs more than 10 DNS lookups".into())),
        ];
        let held = held_domains(&domains, &spf, true, &BTreeSet::new(), None, &BTreeSet::new());
        assert_eq!(held, names(&["lacks.example", "soft.example", "broken.example"]));
        assert_eq!(
            routes(&domains, &held),
            entries(&[
                ("lacks.example", Route::Ipv4Only),
                ("soft.example", Route::Ipv4Only),
                ("none.example", Route::Ipv4),
                ("broken.example", Route::Ipv4Only),
            ])
        );
        let fixed = vec![("lacks.example".to_string(), Spf::Pass)];
        let one = vec![pref("lacks.example", Preference::Default)];
        assert!(held_domains(&one, &fixed, true, &names(&["lacks.example"]), None, &BTreeSet::new()).is_empty());
        assert!(routes(&one, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn a_failed_spf_lookup_changes_nothing_that_is_known_and_holds_what_is_new() {
        let domains = vec![
            pref("free.example", Preference::Default),
            pref("held.example", Preference::Default),
            pref("slow.example", Preference::Ipv6),
        ];
        let spf = vec![
            ("free.example".to_string(), Spf::Unknown("no resolver".into())),
            ("held.example".to_string(), Spf::Unknown("no resolver".into())),
        ];
        let held_now = names(&["held.example"]);
        assert_eq!(held_domains(&domains, &spf, true, &held_now, None, &BTreeSet::new()), held_now);
        assert_eq!(
            held_domains(&domains, &spf, false, &BTreeSet::new(), None, &BTreeSet::new()),
            names(&["free.example", "held.example", "slow.example"])
        );
        assert_eq!(
            held_domains(&domains, &[], true, &held_now, Some("slow.example"), &BTreeSet::new()),
            names(&["held.example", "slow.example"])
        );
        assert_eq!(domains_to_look_up(&domains, Some("slow.example"), &BTreeSet::new()), strs(&["slow.example"]));
        let seen = vec![("slow.example".to_string(), Spf::Pass)];
        assert_eq!(held_domains(&domains, &seen, true, &held_now, Some("slow.example"), &BTreeSet::new()), held_now);
        let seen = vec![("slow.example".to_string(), Spf::Fail)];
        assert_eq!(
            held_domains(&domains, &seen, true, &BTreeSet::new(), Some("slow.example"), &BTreeSet::new()),
            names(&["slow.example"])
        );
    }

    #[test]
    fn a_domain_whose_zone_has_ipv6_off_is_held_at_once() {
        let domains = vec![
            pref("off.example", Preference::Default),
            pref("on.example", Preference::Ipv6),
            forced("forced.example"),
        ];
        let off = names(&["off.example", "forced.example"]);
        let spf = vec![("on.example".to_string(), Spf::Pass)];
        assert_eq!(domains_to_look_up(&domains, None, &off), strs(&["on.example"]));
        assert_eq!(held_domains(&domains, &spf, true, &BTreeSet::new(), None, &off), names(&["off.example"]));
        assert_eq!(
            routes(&domains, &names(&["off.example"])),
            entries(&[("off.example", Route::Ipv4Only), ("on.example", Route::Ipv6), ("forced.example", Route::Ipv6)])
        );
        let spf = vec![("off.example".to_string(), Spf::Pass), ("on.example".to_string(), Spf::Pass)];
        assert!(held_domains(&domains, &spf, true, &names(&["off.example"]), None, &BTreeSet::new()).is_empty());

        let on = sending_v6("ipv4", "inline:{@lacks.example=smtp-ipv4only:,@off.example=smtp-ipv4only:}");
        let mut a = addrs(&on, facts(Some(V6), &[V6]));
        a.ipv6_off = strs(&["off.example"]);
        let prefs = vec![pref("lacks.example", Preference::Default), pref("off.example", Preference::Default)];
        let s = build_settings(&on, &a, &prefs);
        assert!(
            s.notes.iter().any(|n| n.starts_with("Mail from off.example goes out over IPv4 only, because IPv6 is off for that domain under Domains")),
            "{:?}",
            s.notes
        );
        assert!(s.notes.iter().any(|n| n.starts_with("Mail from lacks.example goes out over IPv4 only: when Postfix was last set up")), "{:?}", s.notes);
    }

    #[test]
    fn a_domain_set_to_ipv6_with_force_is_never_held() {
        let domains = vec![forced("mine.example"), pref("other.example", Preference::Ipv6)];
        let spf = vec![
            ("mine.example".to_string(), Spf::Fail),
            ("other.example".to_string(), Spf::Fail),
        ];
        assert_eq!(domains_to_look_up(&domains, None, &BTreeSet::new()), strs(&["other.example"]));
        assert_eq!(domains_to_look_up(&domains, Some("mine.example"), &BTreeSet::new()), Vec::<String>::new());
        let held = held_domains(&domains, &spf, false, &names(&["mine.example"]), Some("mine.example"), &BTreeSet::new());
        assert_eq!(held, names(&["other.example"]));
        assert_eq!(
            routes(&domains, &names(&["mine.example", "other.example"])),
            entries(&[("mine.example", Route::Ipv6), ("other.example", Route::Ipv4Only)])
        );
        let mut v4 = forced("v4.example");
        v4.preference = Preference::Ipv4;
        assert!(!v4.forced_ipv6());
        assert_eq!(
            routes(&[v4], &names(&["v4.example"])),
            entries(&[("v4.example", Route::Ipv4Only)])
        );
    }

    #[test]
    fn a_server_without_a_published_ipv6_is_limited_to_ipv4() {
        let now = legacy();
        let steps = plan(&now, &off());
        assert_eq!(
            steps,
            Plan {
                master: vec![
                    strs(&["-P", "smtp/unix/inet_protocols=ipv4"]),
                    strs(&["-P", "relay/unix/inet_protocols=ipv4"]),
                ],
                ..Plan::default()
            }
        );
        let then = after(&now, &steps);
        assert_eq!(then.sending(), Sending::Ipv4Only);
        assert_eq!(then.preference, "ipv4");
        assert_eq!(then.inet_protocols, "all");
        assert!(plan(&then, &off()).is_empty());
    }

    #[test]
    fn switching_ipv6_on_pins_it_and_sets_the_table_before_it_opens() {
        let closed = after(&legacy(), &plan(&legacy(), &off()));
        let wanted = want(
            Some(Protocol::Ipv6),
            Ipv6Use::From(V6.into()),
            entries(&[("shop.example", Route::Ipv4), ("old.example", Route::Ipv4Only)]),
        );
        let steps = plan(&closed, &wanted);
        assert!(steps.drop.is_empty());
        assert_eq!(
            steps.early,
            vec![
                "smtp_address_preference = ipv6".to_string(),
                format!("smtp_bind_address6 = {V6}"),
                "smtp_bind_address_enforce = yes".to_string(),
            ]
        );
        assert_eq!(
            steps.master,
            vec![
                strs(&["-M", "smtp-ipv4/unix=smtp-ipv4 unix - - y - - smtp -o smtp_address_preference=ipv4"]),
                strs(&["-M", "smtp-ipv4only/unix=smtp-ipv4only unix - - y - - smtp -o inet_protocols=ipv4"]),
            ]
        );
        assert_eq!(
            steps.late,
            vec!["sender_dependent_default_transport_maps = inline:{@old.example=smtp-ipv4only:,@shop.example=smtp-ipv4:}".to_string()]
        );
        assert_eq!(
            steps.open,
            vec![
                strs(&["-P", "-X", "smtp/unix/inet_protocols"]),
                strs(&["-P", "-X", "relay/unix/inet_protocols"]),
            ]
        );
        let on = after(&closed, &steps);
        assert_eq!(on.sending(), Sending::Pinned(V6.into()));
        assert_eq!(on.service("smtp-ipv4").unwrap().setting("smtp_address_preference"), Some("ipv4"));
        assert_eq!(on.service("smtp-ipv4only").unwrap().setting("inet_protocols"), Some("ipv4"));
        assert_eq!(on.service("relay").unwrap().setting("syslog_name"), Some("postfix/$service_name"));
        assert!(plan(&on, &wanted).is_empty());
    }

    #[test]
    fn switching_ipv6_off_closes_it_before_the_table_and_the_address_go() {
        let on = postfix_from(
            &main_cf("ipv6", V6, "inline:{@old.example=smtp-ipv4only:,@shop.example=smtp-ipv4:}"),
            "panel.example.com",
            Some("yes"),
            &format!(
                "{MASTER}smtp-ipv4  unix  -  -  y  -  -  smtp -o smtp_address_preference=ipv4\n\
                 smtp-ipv4only  unix  -  -  y  -  -  smtp -o inet_protocols=ipv4\n"
            ),
        );
        let wanted = want(
            None,
            Ipv6Use::Off,
            entries(&[("shop.example", Route::Ipv4), ("old.example", Route::Ipv4Only)]),
        );
        let steps = plan(&on, &wanted);
        assert!(steps.drop.is_empty() && steps.early.is_empty() && steps.open.is_empty());
        assert_eq!(
            steps.master,
            vec![
                strs(&["-P", "smtp/unix/inet_protocols=ipv4"]),
                strs(&["-P", "relay/unix/inet_protocols=ipv4"]),
            ]
        );
        assert_eq!(
            steps.late,
            vec![
                "sender_dependent_default_transport_maps = ".to_string(),
                "smtp_bind_address6 =".to_string(),
            ]
        );
        let closed = after(&on, &steps);
        assert_eq!(closed.sending(), Sending::Ipv4Only);
        assert_eq!(closed.bind6, None);
        assert_eq!(closed.preference, "ipv6");
        assert!(closed.service("smtp-ipv4").is_some() && closed.service("smtp-ipv4only").is_some());
        assert!(plan(&closed, &wanted).is_empty());
    }

    #[test]
    fn a_change_of_one_domain_touches_only_the_table() {
        let on = postfix_from(
            &main_cf("ipv4", V6, "inline:{@shop.example=smtp-ipv6:}"),
            "panel.example.com",
            Some("yes"),
            &format!("{MASTER}smtp-ipv6  unix  -  -  y  -  -  smtp -o smtp_address_preference=ipv6\n"),
        );
        let keep = want(None, Ipv6Use::From(V6.into()), entries(&[("shop.example", Route::Ipv6)]));
        assert!(plan(&on, &keep).is_empty());

        let more = Desired {
            entries: entries(&[("shop.example", Route::Ipv6), ("blog.example", Route::Ipv6)]),
            ..keep.clone()
        };
        let steps = plan(&on, &more);
        assert_eq!(
            steps,
            Plan {
                late: vec!["sender_dependent_default_transport_maps = inline:{@blog.example=smtp-ipv6:,@shop.example=smtp-ipv6:}".to_string()],
                ..Plan::default()
            }
        );

        let none = Desired { entries: BTreeMap::new(), ..keep.clone() };
        let steps = plan(&on, &none);
        assert_eq!(
            steps,
            Plan {
                early: vec!["sender_dependent_default_transport_maps = ".to_string()],
                ..Plan::default()
            }
        );

        let mut edited = on.clone();
        edited.services.iter_mut().find(|s| s.name == "smtp-ipv6").unwrap().overrides.clear();
        assert_eq!(plan(&edited, &keep).master.len(), 1);

        let moved = Desired { ipv6: Ipv6Use::From("2001:db8:1::2".into()), ..keep };
        assert_eq!(plan(&on, &moved).early, vec!["smtp_bind_address6 = 2001:db8:1::2".to_string()]);
    }

    #[test]
    fn holding_and_releasing_a_domain_needs_its_service_first_and_nothing_else() {
        let on = sending_v6("ipv4", "");
        let hold = want(None, Ipv6Use::From(V6.into()), entries(&[("new.example", Route::Ipv4Only)]));
        let steps = plan(&on, &hold);
        assert_eq!(
            steps,
            Plan {
                master: vec![strs(&[
                    "-M",
                    "smtp-ipv4only/unix=smtp-ipv4only unix - - y - - smtp -o inet_protocols=ipv4"
                ])],
                late: vec!["sender_dependent_default_transport_maps = inline:{@new.example=smtp-ipv4only:}".to_string()],
                ..Plan::default()
            }
        );
        let held = after(&on, &steps);
        assert_eq!(applied_holds(&held.sender_maps), names(&["new.example"]));
        assert_eq!(held.sending(), Sending::Pinned(V6.into()));
        assert!(plan(&held, &hold).is_empty());

        let two = Desired {
            entries: entries(&[("new.example", Route::Ipv4Only), ("other.example", Route::Ipv4Only)]),
            ..hold.clone()
        };
        let steps = plan(&held, &two);
        assert!(steps.master.is_empty());
        assert_eq!(steps.late.len(), 1);

        let free = want(None, Ipv6Use::From(V6.into()), BTreeMap::new());
        let steps = plan(&held, &free);
        assert_eq!(
            steps,
            Plan {
                early: vec!["sender_dependent_default_transport_maps = ".to_string()],
                ..Plan::default()
            }
        );
        assert!(after(&held, &steps).service("smtp-ipv4only").is_some());

        let mut edited = held.clone();
        edited.services.iter_mut().find(|s| s.name == "smtp-ipv4only").unwrap().overrides.clear();
        assert_eq!(plan(&edited, &hold).master.len(), 1);
    }

    #[test]
    fn a_postfix_without_bind_enforce_and_a_server_without_relay_are_handled() {
        let master = MASTER.lines().filter(|l| !l.starts_with("relay")).collect::<Vec<_>>().join("\n");
        let now = postfix_from(&main_cf("ipv4", "", ""), "panel.example.com", None, &master);
        let closed = plan(&now, &off());
        assert_eq!(closed.master, vec![strs(&["-P", "smtp/unix/inet_protocols=ipv4"])]);
        let on = plan(&now, &want(None, Ipv6Use::From(V6.into()), BTreeMap::new()));
        assert_eq!(on.early, vec![format!("smtp_bind_address6 = {V6}")]);
        assert!(on.master.is_empty() && on.late.is_empty() && on.open.is_empty());
    }

    #[test]
    fn a_server_without_ipv4_is_never_limited_to_ipv4() {
        let wanted = want(
            Some(Protocol::Ipv6),
            Ipv6Use::Untouched,
            entries(&[("shop.example", Route::Ipv6)]),
        );
        let steps = plan(&legacy(), &wanted);
        assert_eq!(
            steps,
            Plan {
                early: vec!["smtp_address_preference = ipv6".to_string()],
                ..Plan::default()
            }
        );
        let then = after(&legacy(), &steps);
        assert_eq!(then.sending(), Sending::Unpinned);
        assert!(plan(&then, &wanted).is_empty());
    }

    #[test]
    fn the_ipv4_address_is_pinned_with_the_first_write_and_released_before_anything_else() {
        let pin = Desired { pin4: Pin4::To(V4B.into()), ..off() };
        let closed = after(&legacy(), &plan(&legacy(), &off()));

        let steps = plan(&closed, &pin);
        assert_eq!(
            steps,
            Plan {
                early: vec![
                    format!("vps_panel_smtp_bind_address = {V4B}"),
                    "smtp_bind_address = $vps_panel_smtp_bind_address".to_string(),
                ],
                ..Plan::default()
            }
        );
        let pinned = after(&closed, &steps);
        assert_eq!(pinned.bind4(), Bind4::Ours(Some(V4B.into())));
        assert_eq!(pinned.bind_enforce.as_deref(), Some("no"));
        assert!(plan(&pinned, &pin).is_empty());

        let moved = Desired { pin4: Pin4::To("203.0.113.77".into()), ..off() };
        assert_eq!(
            plan(&pinned, &moved),
            Plan {
                early: vec!["vps_panel_smtp_bind_address = 203.0.113.77".to_string()],
                ..Plan::default()
            }
        );

        let steps = plan(&pinned, &off());
        assert_eq!(
            steps,
            Plan {
                drop: strs(&["smtp_bind_address", "vps_panel_smtp_bind_address"]),
                ..Plan::default()
            }
        );
        let released = after(&pinned, &steps);
        assert_eq!(released.bind4(), Bind4::Unset);
        assert!(plan(&released, &off()).is_empty());

        let keep = Desired { pin4: Pin4::Keep, ..off() };
        assert!(plan(&pinned, &keep).is_empty());
        assert!(plan(&closed, &keep).is_empty());

        let mut broken = pinned.clone();
        broken.bind4_pin = None;
        assert_eq!(plan(&broken, &pin).early, vec![format!("vps_panel_smtp_bind_address = {V4B}")]);
        assert_eq!(plan(&broken, &off()).drop, strs(&["smtp_bind_address", "vps_panel_smtp_bind_address"]));
    }

    #[test]
    fn the_ipv4_pin_and_ipv6_come_on_in_one_write_and_the_pin_goes_before_ipv6_opens() {
        let closed = after(&legacy(), &plan(&legacy(), &off()));
        let wanted = Desired {
            pin4: Pin4::To(V4B.into()),
            ..want(Some(Protocol::Ipv6), Ipv6Use::From(V6.into()), BTreeMap::new())
        };
        let steps = plan(&closed, &wanted);
        assert_eq!(
            steps.early,
            vec![
                "smtp_address_preference = ipv6".to_string(),
                format!("vps_panel_smtp_bind_address = {V4B}"),
                "smtp_bind_address = $vps_panel_smtp_bind_address".to_string(),
                format!("smtp_bind_address6 = {V6}"),
                "smtp_bind_address_enforce = yes".to_string(),
            ]
        );
        assert_eq!(steps.open.len(), 2);
        let on = after(&closed, &steps);
        assert!(plan(&on, &wanted).is_empty());

        let gone = Desired { pin4: Pin4::Off, entries: entries(&[("shop.example", Route::Ipv6)]), ..wanted };
        let steps = plan(&on, &gone);
        assert_eq!(steps.drop, strs(&["smtp_bind_address", "vps_panel_smtp_bind_address"]));
        assert!(steps.early.is_empty());
        assert_eq!(steps.master.len(), 1);
        assert_eq!(steps.late.len(), 1);
    }

    #[test]
    fn an_address_the_operator_set_by_hand_is_never_touched() {
        for value in [V4B, "[203.0.113.9]", "192.0.2.1", "$my_bind_address"] {
            let theirs = by_hand(legacy(), value);
            for pin4 in [Pin4::To(V4.into()), Pin4::To(V4B.into()), Pin4::Off, Pin4::Keep] {
                let wanted = Desired { pin4, ..off() };
                let steps = plan(&theirs, &wanted);
                assert!(steps.drop.is_empty(), "{value}: {steps:?}");
                assert!(steps.early.is_empty(), "{value}: {steps:?}");
                assert_eq!(after(&theirs, &steps).bind4_raw, value);
            }
        }
        let mut replaced = by_hand(legacy(), V4);
        replaced.pin_left_over = true;
        let steps = plan(&replaced, &Desired { pin4: Pin4::To(V4B.into()), ..off() });
        assert_eq!(steps.drop, strs(&["vps_panel_smtp_bind_address"]));
        assert!(steps.early.is_empty());
        let then = after(&replaced, &steps);
        assert_eq!(then.bind4(), Bind4::ByHand(V4.into()));
        assert!(!then.pin_left_over);
        let mut cleared = legacy();
        cleared.pin_left_over = true;
        let steps = plan(&cleared, &Desired { pin4: Pin4::To(V4B.into()), ..off() });
        assert!(steps.drop.is_empty());
        assert_eq!(steps.early.len(), 2);
    }

    #[test]
    fn a_failed_change_is_taken_back_setting_by_setting() {
        let closed = after(&legacy(), &plan(&legacy(), &off()));
        let wanted = Desired {
            pin4: Pin4::To(V4B.into()),
            ..want(
                Some(Protocol::Ipv6),
                Ipv6Use::From(V6.into()),
                entries(&[("shop.example", Route::Ipv6), ("old.example", Route::Ipv4Only)]),
            )
        };
        let steps = plan(&closed, &wanted);
        let touched = [
            "smtp_address_preference",
            BIND4_PIN,
            BIND4,
            "smtp_bind_address6",
            "smtp_bind_address_enforce",
            SENDER_MAPS,
        ];
        let before = explicit(&closed, &touched);
        let back = undo(&steps, &closed, &before);
        assert_eq!(
            back,
            vec![
                strs(&["-P", "relay/unix/inet_protocols=ipv4"]),
                strs(&["-P", "smtp/unix/inet_protocols=ipv4"]),
                strs(&["-e", "sender_dependent_default_transport_maps = "]),
                strs(&["-M", "-X", "smtp-ipv4only/unix"]),
                strs(&["-M", "-X", "smtp-ipv6/unix"]),
                strs(&["-e", "smtp_address_preference = ipv4", "smtp_bind_address6 = "]),
                strs(&["-X", "vps_panel_smtp_bind_address", "smtp_bind_address", "smtp_bind_address_enforce"]),
            ]
        );
        let mut part = closed.clone();
        assert_eq!(shape(&undone(part.clone(), &back)), shape(&closed));
        steps.early.iter().for_each(|s| set_main(&mut part, s));
        assert_eq!(shape(&undone(part.clone(), &back)), shape(&closed));
        steps.master.iter().for_each(|args| edit_master(&mut part, args));
        assert_eq!(shape(&undone(part.clone(), &back)), shape(&closed));
        steps.late.iter().for_each(|s| set_main(&mut part, s));
        assert_eq!(shape(&undone(part.clone(), &back)), shape(&closed));
        assert_eq!(shape(&undone(after(&closed, &steps), &back)), shape(&closed));
    }

    #[test]
    fn taking_a_change_back_restores_a_replaced_service_and_a_dropped_pin() {
        let on = pinned4(
            postfix_from(
                &main_cf("ipv6", V6, "inline:{@shop.example=smtp-ipv6:}"),
                "panel.example.com",
                Some("yes"),
                &format!("{MASTER}smtp-ipv6  unix  -  -  n  -  -  smtp -o smtp_helo_name=x.example\n"),
            ),
            V4B,
        );

        let wanted = want(None, Ipv6Use::From(V6.into()), entries(&[("shop.example", Route::Ipv6)]));
        let steps = plan(&on, &wanted);
        assert_eq!(steps.drop, strs(&[BIND4, BIND4_PIN]));
        assert_eq!(steps.master.len(), 1);
        let back = undo(&steps, &on, &explicit(&on, &[BIND4, BIND4_PIN]));
        assert_eq!(
            back,
            vec![
                strs(&[
                    "-M",
                    "smtp-ipv6/unix=smtp-ipv6  unix  -  -  n  -  -  smtp -o smtp_helo_name=x.example"
                ]),
                strs(&[
                    "-e",
                    "smtp_bind_address = $vps_panel_smtp_bind_address",
                    "vps_panel_smtp_bind_address = 203.0.113.9"
                ]),
            ]
        );

        let steps = plan(&on, &Desired { pin4: Pin4::To(V4B.into()), ..off() });
        let back = undo(&steps, &on, &explicit(&on, &[SENDER_MAPS, "smtp_bind_address6"]));
        assert_eq!(
            back,
            vec![
                strs(&[
                    "-e",
                    "sender_dependent_default_transport_maps = inline:{@shop.example=smtp-ipv6:}",
                    "smtp_bind_address6 = 2001:db8:1::1"
                ]),
                strs(&["-P", "-X", "relay/unix/inet_protocols"]),
                strs(&["-P", "-X", "smtp/unix/inet_protocols"]),
            ]
        );
        assert!(back.iter().flatten().all(|arg| !arg.contains("myhostname") && !arg.contains("tls")));
    }

    #[test]
    fn the_ipv6_address_is_the_published_one_on_an_interface() {
        let p = legacy();
        assert_eq!(mail_ipv6(Some(&p), &facts(Some(V6), &[V6])).as_deref(), Some(V6));
        assert_eq!(mail_ipv6(Some(&p), &facts(Some("2606:4700::1"), &[V6])), None);
        assert_eq!(mail_ipv6(Some(&p), &facts(None, &[V6])), None);
        assert_eq!(mail_ipv6(None, &facts(Some(V6), &[V6])).as_deref(), Some(V6));

        let mut pinned = legacy();
        pinned.bind6 = Some(V6.into());
        assert_eq!(mail_ipv6(Some(&pinned), &facts(None, &[V6])).as_deref(), Some(V6));
        assert_eq!(mail_ipv6(Some(&pinned), &facts(None, &[])), None);
        assert_eq!(
            mail_ipv6(Some(&pinned), &facts(Some("2001:db8:1::2"), &[V6, "2001:db8:1::2"])).as_deref(),
            Some("2001:db8:1::2")
        );
        pinned.inet_protocols = "ipv4".into();
        assert_eq!(mail_ipv6(Some(&pinned), &facts(Some(V6), &[V6])), None);
    }

    #[test]
    fn the_address_chosen_counts_for_mail_and_one_the_panel_picked_does_not() {
        let p = legacy();
        let other = "2001:db8:1::2";
        assert_eq!(mail_ipv6(Some(&p), &chosen(Some(V6), &[V6, other], other)).as_deref(), Some(other));
        assert_eq!(mail_ipv6(Some(&p), &chosen(None, &[V6], V6)).as_deref(), Some(V6));
        assert_eq!(mail_ipv6(Some(&p), &chosen(Some(V6), &[V6], other)), None);
        let mut pinned = legacy();
        pinned.bind6 = Some(V6.into());
        assert_eq!(mail_ipv6(Some(&pinned), &chosen(None, &[V6], other)), None);
        let picked = facts(None, &[V6]);
        assert_eq!(picked.address().as_deref(), Some(V6));
        assert_eq!(mail_ipv6(Some(&p), &picked), None);
        let a = addrs(&p, picked);
        assert!(a.ipv6.is_none());
        assert!(a.ipv6_missing.unwrap().contains("outgoing mail does not use it"));
    }

    #[test]
    fn the_ipv4_address_is_pinned_only_when_the_kernel_would_pick_another_and_it_is_safe() {
        assert_eq!(ipv4_source(Some(V4), &one_v4(), None), Ipv4Source::AsPublished);
        assert_eq!(
            ipv4_source(Some(V4B), &two_v4(), Some("eth0")),
            Ipv4Source::Pin { default: V4.into() }
        );
        let two_links = facts4(&[V4B], &[("eth0", V4), ("eth1", V4B)]);
        match ipv4_source(Some(V4B), &two_links, Some("eth0")) {
            Ipv4Source::CannotPin { default, why } => {
                assert_eq!(default, V4);
                assert!(why.contains("would leave through eth0, not through eth1"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            ipv4_source(Some(V4B), &two_links, Some("eth1")),
            Ipv4Source::Pin { default: V4.into() }
        );
        assert!(matches!(ipv4_source(Some(V4B), &two_v4(), None), Ipv4Source::CannotPin { .. }));

        let nat = facts4(&[V4], &[("ens5", "172.31.20.4")]);
        assert_eq!(ipv4_source(Some(V4), &nat, None), Ipv4Source::AsPublished);
        let mut vpn = two_v4();
        vpn.default_source = Some("10.8.0.2".into());
        assert_eq!(ipv4_source(Some(V4B), &vpn, Some("eth0")), Ipv4Source::AsPublished);
        let lan = facts4(&["192.168.1.10"], &[("eth0", "192.168.1.11"), ("eth0", "192.168.1.10")]);
        assert_eq!(ipv4_source(Some("192.168.1.10"), &lan, Some("eth0")), Ipv4Source::AsPublished);
        let mut dark = two_v4();
        dark.default_source = None;
        assert_eq!(ipv4_source(Some(V4B), &dark, None), Ipv4Source::Unknown);
        assert_eq!(ipv4_source(None, &two_v4(), None), Ipv4Source::AsPublished);
    }

    #[test]
    fn the_pin_follows_the_published_address_and_survives_a_failed_lookup() {
        let closed = after(&legacy(), &plan(&legacy(), &off()));
        let a = addrs_from(Some(&closed), facts(None, &[]), two_v4(), Some("eth0"));
        assert_eq!(a.ipv4.as_deref(), Some(V4B));
        assert_eq!(pin4_wanted(&closed, &a), Pin4::To(V4B.into()));
        let a = addrs_from(Some(&closed), facts(None, &[]), one_v4(), None);
        assert_eq!(pin4_wanted(&closed, &a), Pin4::Off);
        let a = addrs_from(Some(&closed), facts(None, &[]), two_v4(), Some("eth9"));
        assert_eq!(pin4_wanted(&closed, &a), Pin4::Off);

        let mut relayed = closed.clone();
        relayed.relayhost = "[smtp.example.net]:587".into();
        let a = addrs_from(Some(&relayed), facts(None, &[]), two_v4(), Some("eth0"));
        assert_eq!(pin4_wanted(&relayed, &a), Pin4::Off);

        let pinned = pinned4(closed.clone(), V4B);
        let mut no_lookup = two_v4();
        no_lookup.named.clear();
        assert_eq!(mail_ipv4(Some(&pinned), &no_lookup).as_deref(), Some(V4B));
        let a = addrs_from(Some(&pinned), facts(None, &[]), no_lookup.clone(), Some("eth0"));
        assert_eq!(pin4_wanted(&pinned, &a), Pin4::To(V4B.into()));
        assert!(plan(&pinned, &Desired { pin4: pin4_wanted(&pinned, &a), ..off() }).is_empty());
        assert_eq!(mail_ipv4(Some(&closed), &no_lookup).as_deref(), Some(V4));
        assert_eq!(mail_ipv4(Some(&by_hand(closed.clone(), V4B)), &no_lookup).as_deref(), Some(V4));
        let mut left = no_lookup.clone();
        left.interfaces.retain(|(_, ip)| ip != V4B);
        assert_eq!(mail_ipv4(Some(&pinned), &left).as_deref(), Some(V4));
        let a = addrs_from(Some(&pinned), facts(None, &[]), left.clone(), None);
        assert_eq!(pin4_wanted(&pinned, &a), Pin4::Off);

        let mut dark = two_v4();
        dark.default_source = None;
        let a = addrs_from(Some(&pinned), facts(None, &[]), dark.clone(), None);
        assert_eq!(pin4_wanted(&pinned, &a), Pin4::Keep);
        let moved = pinned4(closed.clone(), "192.0.2.77");
        let a = addrs_from(Some(&moved), facts(None, &[]), dark, None);
        assert_eq!(pin4_wanted(&moved, &a), Pin4::Off);
    }

    #[test]
    fn the_reason_for_no_ipv6_says_what_to_do() {
        let p = legacy();
        let r = ipv6_missing_reason(Some(&p), &facts(None, &["fd00::5", V6]), "panel.example.com");
        assert!(r.contains(&format!("choose {V6} there")), "{r}");
        assert!(r.contains("Settings > DNS & SSL > IPv6"), "{r}");
        assert!(r.contains("switch IPv6 on for that domain under Domains"), "{r}");
        assert!(r.contains("reverse DNS") && !r.contains("Reconcile"), "{r}");
        let r = ipv6_missing_reason(Some(&p), &chosen(None, &[V6], "2001:db8:9::9"), "panel.example.com");
        assert!(r.contains("2001:db8:9::9, is not an address of this server any more"), "{r}");
        let r = ipv6_missing_reason(Some(&p), &facts(Some("2606:4700::1"), &[V6]), "panel.example.com");
        assert!(r.contains("not an address of this server"), "{r}");
        assert_eq!(
            ipv6_missing_reason(Some(&p), &facts(None, &[]), "panel.example.com"),
            "This server has no public IPv6 address."
        );
        let mut ip_only = facts(None, &[V6]);
        ip_only.host = V4.into();
        let r = ipv6_missing_reason(Some(&p), &ip_only, "vps.local");
        assert!(r.contains("no panel hostname is set"), "{r}");
        let mut v4_only = legacy();
        v4_only.inet_protocols = "ipv4".into();
        let r = ipv6_missing_reason(Some(&v4_only), &facts(Some(V6), &[V6]), "panel.example.com");
        assert!(r.contains("inet_protocols = ipv4"), "{r}");
    }

    #[test]
    fn ipv6_is_only_used_when_it_was_checked_or_forced() {
        let save = Trigger::Save { force: false };
        let forced = Trigger::Save { force: true };
        assert!(!use_ipv6(false, false, true, forced, true));
        assert!(!needs_check(false, false, true, save));

        assert!(!needs_check(true, true, false, Trigger::Startup));
        assert!(use_ipv6(true, true, false, Trigger::Startup, false));
        assert!(needs_check(true, false, true, Trigger::Startup));
        assert!(use_ipv6(true, false, false, Trigger::Startup, true));
        assert!(!use_ipv6(true, false, true, Trigger::Startup, false));

        assert!(needs_check(true, false, false, save));
        assert!(use_ipv6(true, false, false, save, true));
        assert!(!use_ipv6(true, false, false, save, false));
        assert!(needs_check(true, true, false, save));
        assert!(!use_ipv6(true, true, false, save, false));

        assert!(!needs_check(true, false, true, forced));
        assert!(use_ipv6(true, false, true, forced, false));
        assert!(!needs_check(true, true, true, save));
        assert!(use_ipv6(true, true, true, save, false));
        assert!(!use_ipv6(true, false, false, forced, false));

        let added = Trigger::DomainAdded("new.example");
        for wants in [false, true] {
            assert!(!needs_check(true, true, wants, added) && !needs_check(true, false, wants, added));
            assert!(use_ipv6(true, true, wants, added, false));
            assert!(!use_ipv6(true, false, wants, added, true));
        }
    }

    #[test]
    fn settings_report_what_postfix_does_not_what_was_asked() {
        let prefs = vec![
            pref("shop.example", Preference::Ipv6),
            pref("blog.example", Preference::Default),
            pref("old.example", Preference::Ipv4),
        ];
        let mut off = legacy();
        off.preference = "ipv6".into();
        off.services.iter_mut().find(|s| s.name == "smtp" && s.kind == "unix").unwrap()
            .overrides.push(("inet_protocols".into(), "ipv4".into()));
        let s = build_settings(&off, &addrs(&off, facts(None, &[V6])), &prefs);
        assert_eq!(s.default_protocol, Protocol::Ipv6);
        assert_eq!(s.server_ipv4.as_deref(), Some(V4));
        assert_eq!(s.server_ipv6, None);
        assert!(!s.ipv6_active);
        assert_eq!(
            s.domains.iter().map(|d| (d.name.as_str(), d.preference, d.effective)).collect::<Vec<_>>(),
            vec![
                ("blog.example", Preference::Default, Protocol::Ipv4),
                ("old.example", Preference::Ipv4, Protocol::Ipv4),
                ("shop.example", Preference::Ipv6, Protocol::Ipv4),
            ]
        );
        assert!(s.notes[0].starts_with("Outgoing mail uses IPv4 only. This server has the IPv6 address"), "{:?}", s.notes);
        assert!(s.notes[1].contains("IPv6 is chosen, but mail goes out over IPv4"), "{:?}", s.notes);

        let on = sending_v6("ipv4", "inline:{@old.example=smtp-ipv4:,@shop.example=smtp-ipv6:}");
        let s = build_settings(&on, &addrs(&on, facts(Some(V6), &[V6])), &prefs);
        assert_eq!(s.server_ipv6.as_deref(), Some(V6));
        assert!(s.ipv6_active);
        assert_eq!(
            s.domains.iter().map(|d| d.effective).collect::<Vec<_>>(),
            vec![Protocol::Ipv4, Protocol::Ipv4, Protocol::Ipv6]
        );
        assert_eq!(
            s.notes,
            vec![format!("Postfix tries IPv4 first, from {V4}, and falls back to IPv6 ({V6}).")]
        );

        let drift = sending_v6("ipv4", "");
        let s = build_settings(&drift, &addrs(&drift, facts(Some(V6), &[V6])), &prefs);
        assert_eq!(s.domains[2].effective, Protocol::Ipv4);
        assert!(s.notes.iter().any(|n| n.contains("does not route old.example, shop.example as chosen yet")), "{:?}", s.notes);
        let stray = sending_v6("ipv4", "inline:{@blog.example=smtp-ipv6:,@old.example=smtp-ipv4:,@shop.example=smtp-ipv6:}");
        let s = build_settings(&stray, &addrs(&stray, facts(Some(V6), &[V6])), &prefs);
        assert!(s.notes.iter().any(|n| n.contains("does not route blog.example as chosen yet")), "{:?}", s.notes);
    }

    #[test]
    fn a_held_domain_shows_as_ipv4_and_a_note_says_why_and_what_to_do() {
        let prefs = vec![
            pref("blog.example", Preference::Default),
            forced("mine.example"),
            pref("shop.example", Preference::Ipv6),
        ];
        let on = sending_v6(
            "ipv6",
            "inline:{@blog.example=smtp-ipv4only:,@mine.example=smtp-ipv6:,@shop.example=smtp-ipv4only:}",
        );
        let a = addrs(&on, facts(Some(V6), &[V6]));
        assert!(a.sends_ipv6);
        assert_eq!(a.held, strs(&["blog.example", "shop.example"]));
        let s = build_settings(&on, &a, &prefs);
        assert_eq!(
            s.domains.iter().map(|d| (d.name.as_str(), d.preference, d.effective)).collect::<Vec<_>>(),
            vec![
                ("blog.example", Preference::Default, Protocol::Ipv4),
                ("mine.example", Preference::Ipv6, Protocol::Ipv6),
                ("shop.example", Preference::Ipv6, Protocol::Ipv4),
            ]
        );
        assert_eq!(s.notes.len(), 2, "{:?}", s.notes);
        let note = &s.notes[1];
        assert!(note.starts_with("Mail from blog.example, shop.example goes out over IPv4 only"), "{note}");
        assert!(note.contains(&format!("their SPF record did not allow mail from {V6}")), "{note}");
        assert!(note.contains("Run the DNS check of those domains") && note.contains("save this setting again"), "{note}");
        assert!(!s.notes.iter().any(|n| n.contains("as chosen yet")), "{:?}", s.notes);

        let wrong = sending_v6("ipv6", "inline:{@mine.example=smtp-ipv4only:}");
        let s = build_settings(&wrong, &addrs(&wrong, facts(Some(V6), &[V6])), &prefs[1..2]);
        assert!(s.notes.iter().any(|n| n.contains("does not route mine.example as chosen yet")), "{:?}", s.notes);
        assert!(!s.notes.iter().any(|n| n.contains("goes out over IPv4 only")), "{:?}", s.notes);

        let mut closed = on.clone();
        closed.services.iter_mut().find(|s| s.name == "smtp" && s.kind == "unix").unwrap()
            .overrides.push(("inet_protocols".into(), "ipv4".into()));
        let a = addrs(&closed, facts(Some(V6), &[V6]));
        assert!(!a.sends_ipv6 && a.held.is_empty());
    }

    #[test]
    fn notes_say_where_ipv4_mail_leaves_from_when_that_is_not_plain() {
        let closed = after(&legacy(), &plan(&legacy(), &off()));
        let ipv4_only = |p: &Postfix, f4: Ipv4Facts, dev: Option<&str>| {
            let a = addrs_from(Some(p), facts(None, &[]), f4, dev);
            build_settings(p, &a, &[]).notes
        };
        assert_eq!(ipv4_only(&closed, one_v4(), None).len(), 1);

        let notes = ipv4_only(&pinned4(closed.clone(), V4B), two_v4(), Some("eth0"));
        assert!(notes[1].contains(&format!("would send from {V4} by itself. Postfix is set to send from {V4B}")), "{notes:?}");
        let notes = ipv4_only(&closed, two_v4(), Some("eth0"));
        assert!(notes[1].contains(&format!("Save this setting to make Postfix send from {V4B}")), "{notes:?}");
        let two_links = facts4(&[V4B], &[("eth0", V4), ("eth1", V4B)]);
        let notes = ipv4_only(&closed, two_links, Some("eth0"));
        assert!(notes[1].contains(&format!("sends IPv4 mail from {V4}")), "{notes:?}");
        assert!(notes[1].contains("would leave through eth0, not through eth1"), "{notes:?}");
        assert!(notes[1].contains(&format!("Point the panel hostname at {V4}")), "{notes:?}");

        let notes = ipv4_only(&pinned4(closed.clone(), "192.0.2.77"), two_v4(), Some("eth0"));
        assert!(notes[1].contains("still set to send IPv4 mail from 192.0.2.77, which is no longer an address of this server"), "{notes:?}");
        assert!(notes[1].contains("Save this setting to release it"), "{notes:?}");
        assert_eq!(notes.len(), 2, "{notes:?}");

        let notes = ipv4_only(&by_hand(closed.clone(), V4), two_v4(), Some("eth0"));
        assert!(notes[1].contains(&format!("set by hand to send IPv4 mail from {V4}")), "{notes:?}");
        assert!(notes[1].contains(&format!("A and SPF records publish {V4B}")), "{notes:?}");
        assert!(notes[1].contains("postconf -X smtp_bind_address"), "{notes:?}");
        assert_eq!(ipv4_only(&by_hand(closed.clone(), V4B), two_v4(), Some("eth0")).len(), 1);
        let nat = facts4(&[V4], &[("ens5", "172.31.20.4"), ("ens6", "172.31.30.4")]);
        assert_eq!(ipv4_only(&by_hand(closed.clone(), "172.31.30.4"), nat, None).len(), 1);

        let mut relayed = by_hand(closed.clone(), V4);
        relayed.relayhost = "[smtp.example.net]:587".into();
        let notes = ipv4_only(&relayed, two_v4(), Some("eth0"));
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[1].contains("[smtp.example.net]:587"), "{notes:?}");
    }

    #[test]
    fn the_start_waits_only_for_an_ipv6_address_that_mail_uses() {
        assert_eq!(used_ipv6(&sending_v6("ipv4", "")).as_deref(), Some(V6));
        assert_eq!(used_ipv6(&legacy()), None);
    }

    #[test]
    fn notes_cover_a_ready_but_unused_ipv6_a_hand_set_order_and_a_relay() {
        let mut off = legacy();
        off.services.iter_mut().find(|s| s.name == "smtp" && s.kind == "unix").unwrap()
            .overrides.push(("inet_protocols".into(), "ipv4".into()));
        off.preference = "any".into();
        off.relayhost = "[smtp.example.net]:587".into();
        let s = build_settings(&off, &addrs(&off, facts(Some(V6), &[V6])), &[]);
        assert_eq!(s.default_protocol, Protocol::Ipv4);
        assert_eq!(s.server_ipv6.as_deref(), Some(V6));
        assert!(!s.ipv6_active);
        assert!(s.notes[0].contains("switched on once its check passes"), "{:?}", s.notes);
        assert!(s.notes.iter().any(|n| n.contains("smtp_address_preference = any")), "{:?}", s.notes);
        assert!(s.notes.iter().any(|n| n.contains("[smtp.example.net]:587")), "{:?}", s.notes);

        let s = build_settings(&legacy(), &addrs(&legacy(), facts(None, &[])), &[]);
        assert!(s.ipv6_active);
        assert!(s.notes[0].contains("can still send over IPv6 from an address nothing vouches for"), "{:?}", s.notes);

        let v6_only = addrs_from(Some(&legacy()), facts(None, &[V6]), Ipv4Facts::default(), None);
        assert!(!v6_only.has_ipv4);
        let s = build_settings(&legacy(), &v6_only, &[]);
        assert!(s.notes[0].contains("left to send over IPv6 as it is"), "{:?}", s.notes);
    }

    #[test]
    fn the_json_is_the_contracts() {
        let s = MailIpSettings {
            default_protocol: Protocol::Ipv4,
            server_ipv4: Some(V4.into()),
            server_ipv6: None,
            domains: vec![MailIpDomain {
                name: "example.com".into(),
                preference: Preference::Default,
                effective: Protocol::Ipv4,
            }],
            notes: vec![],
            ipv6_active: false,
        };
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({
                "default_protocol": "ipv4",
                "server_ipv4": V4,
                "server_ipv6": null,
                "domains": [{ "name": "example.com", "preference": "default", "effective": "ipv4" }],
                "notes": [],
                "ipv6_active": false,
            })
        );
        assert!(force_flag(&serde_json::json!({ "force": true })));
        assert!(!force_flag(&serde_json::json!({ "force": "yes" })));
        assert!(!force_flag(&serde_json::json!({})));
    }

    async fn main_cf_now() -> BTreeMap<String, String> {
        let mut main = parse_postconf(&postconf(&["-n"]).await.unwrap());
        main.remove("config_directory");
        main
    }

    async fn master_cf_now() -> Vec<String> {
        let mut lines: Vec<String> = postconf(&["-M"])
            .await
            .unwrap()
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        lines.sort();
        lines
    }

    #[tokio::test]
    #[ignore = "edits the Postfix configuration MAIL_CONFIG names; point it at a copy (see above)"]
    async fn real_postfix_takes_the_settings_and_gives_them_back() {
        let dir = std::env::var("MAIL_CONFIG").expect("set MAIL_CONFIG to a copy of /etc/postfix");
        assert!(!dir.starts_with("/etc"), "MAIL_CONFIG must name a copy, not {dir}");

        let start = read_postfix().await.unwrap();
        converge(&start, &off()).await.unwrap();
        let closed = read_postfix().await.unwrap();
        assert_eq!(closed.sending(), Sending::Ipv4Only);
        assert_eq!(closed.bind4(), Bind4::Unset);
        assert!(!closed.pin_left_over);
        assert!(plan(&closed, &off()).is_empty());

        let wanted = Desired {
            pin4: Pin4::To(V4B.into()),
            ..want(
                Some(Protocol::Ipv6),
                Ipv6Use::From(V6.into()),
                entries(&[
                    ("a.example", Route::Ipv4Only),
                    ("b.example", Route::Ipv6),
                    ("c.example", Route::Ipv4),
                ]),
            )
        };
        assert!(converge(&closed, &wanted).await.unwrap());
        let on = read_postfix().await.unwrap();
        assert_eq!(on.sending(), Sending::Pinned(V6.into()));
        assert_eq!(on.default_protocol(), Protocol::Ipv6);
        assert_eq!(on.bind4(), Bind4::Ours(Some(V4B.into())));
        assert_eq!(applied_entries(&on.sender_maps), wanted.entries);
        for route in Route::ALL {
            assert!(on.service(route.service()).is_some_and(|s| service_sends(s, route)), "{route:?}");
        }
        assert_eq!(postconf(&["-xh", BIND4]).await.unwrap().trim(), V4B);
        let table = build_table(&wanted.entries).unwrap();
        for (domain, route) in &wanted.entries {
            let key = format!("@{domain}");
            let got = exec::run("postmap", ["-q", key.as_str(), table.as_str()]).await.unwrap();
            assert_eq!(got.stdout.trim(), format!("{}:", route.service()));
        }
        assert!(!converge(&on, &wanted).await.unwrap());
        let (main_on, master_on) = (main_cf_now().await, master_cf_now().await);

        let refused = Desired {
            ipv6: Ipv6Use::From("2001:DB8:1::2".into()),
            pin4: Pin4::Off,
            entries: entries(&[("d.example", Route::Ipv4Only)]),
            ..wanted.clone()
        };
        let err = converge(&on, &refused).await.unwrap_err();
        assert!(err.to_string().contains("did not take the new settings"), "{err}");
        assert_eq!(main_cf_now().await, main_on);
        assert_eq!(master_cf_now().await, master_on);

        let steps = plan(&on, &off());
        assert!(!steps.drop.is_empty() && !steps.master.is_empty() && !steps.late.is_empty());
        let back = undo(&steps, &on, &main_cf_values(&steps).await.unwrap());
        run_plan(&steps).await.unwrap();
        assert_eq!(read_postfix().await.unwrap().sending(), Sending::Ipv4Only);
        postconf(&[
            "-e",
            "smtpd_tls_cert_file = /etc/vps-panel/certs/new.example.com/fullchain.pem",
            "myhostname = new.example.com",
        ])
        .await
        .unwrap();
        for call in &back {
            postconf_owned(call).await.unwrap();
        }
        let mut expected = main_on.clone();
        expected.insert(
            "smtpd_tls_cert_file".into(),
            "/etc/vps-panel/certs/new.example.com/fullchain.pem".into(),
        );
        expected.insert("myhostname".into(), "new.example.com".into());
        assert_eq!(main_cf_now().await, expected);
        assert_eq!(master_cf_now().await, master_on);
        exec::run("postfix", ["check"]).await.unwrap();

        postconf(&["-e", "smtp_bind_address = 192.0.2.1"]).await.unwrap();
        let theirs = read_postfix().await.unwrap();
        assert_eq!(theirs.bind4(), Bind4::ByHand("192.0.2.1".into()));
        assert!(theirs.pin_left_over);
        assert!(converge(&theirs, &wanted).await.unwrap());
        let theirs = read_postfix().await.unwrap();
        assert_eq!(theirs.bind4(), Bind4::ByHand("192.0.2.1".into()));
        assert!(!theirs.pin_left_over);
        assert!(!main_cf_now().await.contains_key(BIND4_PIN));

        assert!(converge(&theirs, &off()).await.unwrap());
        let end = read_postfix().await.unwrap();
        assert_eq!(end.sending(), Sending::Ipv4Only);
        assert_eq!(end.bind6, None);
        assert!(applied_entries(&end.sender_maps).is_empty());
        assert_eq!(end.bind4(), Bind4::ByHand("192.0.2.1".into()));
        assert!(end.service("smtp-ipv4only").is_some());
        exec::run("postfix", ["check"]).await.unwrap();
    }

    #[test]
    fn a_forced_domain_gets_ipv6_for_itself_only() {
        let now = after(&legacy(), &plan(&legacy(), &off()));
        let forced_only = want(None, Ipv6Use::ForcedOnly(V6.into()), entries(&[("shop.example", Route::Ipv6)]));
        let steps = plan(&now, &forced_only);
        assert!(steps.open.is_empty(), "the stock services stay limited to IPv4");
        let done = after(&now, &steps);
        assert_eq!(done.sending(), Sending::Ipv4Only);
        assert_eq!(done.forced_only(), Some(V6));
        assert_eq!(done.bind6.as_deref(), Some(V6));
        assert!(done.service("smtp-ipv6").is_some_and(|s| service_sends(s, Route::Ipv6)));
        assert!(plan(&done, &forced_only).is_empty(), "settled in one run");

        let full = sending_v6("ipv4", "");
        assert_eq!(full.forced_only(), None);
        let closed = after(&full, &plan(&full, &forced_only));
        assert_eq!(closed.sending(), Sending::Ipv4Only);
        assert_eq!(closed.forced_only(), Some(V6));

        let open = want(None, Ipv6Use::From(V6.into()), entries(&[("shop.example", Route::Ipv6)]));
        let opened = after(&closed, &plan(&closed, &open));
        assert_eq!(opened.sending(), Sending::Pinned(V6.into()));
        assert_eq!(opened.forced_only(), None);
    }

    fn forced_only_postfix() -> Postfix {
        let now = after(&legacy(), &plan(&legacy(), &off()));
        let forced_only = want(None, Ipv6Use::ForcedOnly(V6.into()), entries(&[("shop.example", Route::Ipv6)]));
        after(&now, &plan(&now, &forced_only))
    }

    #[test]
    fn a_failed_lookup_keeps_the_address_the_forced_domains_send_from() {
        let p = forced_only_postfix();
        assert_eq!(p.forced_only(), Some(V6));
        assert_eq!(mail_ipv6(Some(&p), &facts(None, &[V6])).as_deref(), Some(V6));
        assert_eq!(mail_ipv6(Some(&p), &facts(None, &[])), None);
        assert_eq!(mail_ipv6(Some(&p), &facts(Some("2606:4700::1"), &[V6])), None);
        let limited = after(&legacy(), &plan(&legacy(), &off()));
        assert_eq!(limited.forced_only(), None);
        assert_eq!(mail_ipv6(Some(&limited), &facts(None, &[V6])), None);
    }

    #[test]
    fn without_the_database_the_forced_domains_come_from_the_table() {
        let p = forced_only_postfix();
        assert_eq!(forced_domains(&p, None), vec!["shop.example".to_string()]);
        let prefs = vec![pref("example.com", Preference::Ipv6), forced("other.example")];
        assert_eq!(forced_domains(&p, Some(prefs.as_slice())), vec!["other.example".to_string()]);
        let full = sending_v6("ipv4", "");
        assert!(forced_domains(&full, None).is_empty());
        let limited = after(&legacy(), &plan(&legacy(), &off()));
        assert!(forced_domains(&limited, None).is_empty());
    }
}
