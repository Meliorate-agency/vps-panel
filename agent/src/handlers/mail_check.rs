use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::handlers::dns::ZoneIpv6;
use crate::handlers::mail::mail_conn;
use crate::handlers::mail_ip::{self, Bind4, Ipv4Source, MailAddrs};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use futures::StreamExt;
use mysql_async::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const DKIM_SELECTOR: &str = "default";
const RESOLVERS: [&str; 3] = ["1.1.1.1", "8.8.8.8", "9.9.9.9"];
const DIG_TIMEOUT: Duration = Duration::from_secs(4);
const SPF_SWEEP_TIMEOUT: Duration = Duration::from_secs(12);
const CHECK_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MailCheckItem {
    pub id: String,
    pub label: String,
    pub status: Status,
    pub detail: String,
}

fn item(id: &str, label: &str, status: Status, detail: impl Into<String>) -> MailCheckItem {
    MailCheckItem {
        id: id.to_string(),
        label: label.to_string(),
        status,
        detail: detail.into(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MailIpFamilyCheck {
    pub address: Option<String>,
    pub ready: bool,
    pub checks: Vec<MailCheckItem>,
}

#[derive(Serialize)]
pub struct MailIpCheck {
    pub helo_host: String,
    pub ipv4: MailIpFamilyCheck,
    pub ipv6: MailIpFamilyCheck,
}

#[derive(Serialize)]
pub struct MailDomainDnsCheck {
    pub domain: String,
    pub managed: bool,
    pub checks: Vec<MailCheckItem>,
}

fn is_ready(address: Option<&str>, checks: &[MailCheckItem]) -> bool {
    address.is_some() && !checks.iter().any(|c| c.status == Status::Fail)
}

pub(crate) fn not_ready_message(check: &MailIpFamilyCheck) -> String {
    let failed: Vec<&MailCheckItem> = check
        .checks
        .iter()
        .filter(|c| c.status == Status::Fail)
        .collect();
    let mut msg = String::from("IPv6 is not ready to send mail from.");
    if let Some(first) = failed.first() {
        msg.push(' ');
        msg.push_str(&first.detail);
    }
    if failed.len() > 1 {
        msg.push_str(&format!(
            " ({} more: run the check to see them.)",
            failed.len() - 1
        ));
    }
    msg
}

pub(crate) type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Lookup {
    Records(Vec<String>),
    Empty,
    Failed(String),
}

pub(crate) trait Resolver: Send + Sync {
    fn lookup<'a>(&'a self, name: &'a str, rtype: &'a str) -> BoxFut<'a, Lookup>;
}

#[derive(Default)]
pub(crate) struct Dig {
    cache: tokio::sync::Mutex<HashMap<(String, String), Lookup>>,
    down: std::sync::Mutex<Option<String>>,
}

impl Dig {
    fn down(&self) -> Option<String> {
        self.down.lock().ok().and_then(|d| d.clone())
    }

    fn set_down(&self, why: &str) -> Lookup {
        if let Ok(mut d) = self.down.lock() {
            *d = Some(why.to_string());
        }
        Lookup::Failed(why.to_string())
    }

    async fn query(&self, name: &str, rtype: &str) -> Lookup {
        if let Some(why) = self.down() {
            return Lookup::Failed(why);
        }
        let mut saw_empty = false;
        let mut no_reply = 0;
        for resolver in RESOLVERS {
            let Some(args) = dig_args(name, rtype, resolver) else {
                return Lookup::Failed(format!("{name} is not a name that can be looked up"));
            };
            match tokio::time::timeout(DIG_TIMEOUT, exec::run("dig", args)).await {
                Ok(Ok(out)) => {
                    let records = parse_dig_short(&out.stdout, rtype);
                    if !records.is_empty() {
                        return Lookup::Records(records);
                    }
                    if saw_empty {
                        return Lookup::Empty;
                    }
                    saw_empty = true;
                }
                Ok(Err(AgentError::Io(e))) if e.kind() == std::io::ErrorKind::NotFound => {
                    return self.set_down(
                        "dig is not installed on this server (apt install bind9-dnsutils)",
                    );
                }
                Ok(Err(AgentError::Subprocess { code: 9, .. })) | Err(_) => no_reply += 1,
                Ok(Err(_)) => {}
            }
        }
        if saw_empty {
            return Lookup::Empty;
        }
        if no_reply == RESOLVERS.len() {
            return self.set_down("this server could not reach a public DNS resolver");
        }
        Lookup::Failed(format!("dig could not look up {name}"))
    }
}

fn dig_args(name: &str, rtype: &str, resolver: &str) -> Option<Vec<String>> {
    let mut args = vec![
        "+short".to_string(),
        "+time=2".to_string(),
        "+tries=1".to_string(),
        format!("@{resolver}"),
    ];
    if rtype == "PTR" {
        let addr = name.parse::<IpAddr>().ok()?;
        args.extend(["-x".to_string(), addr.to_string()]);
        return Some(args);
    }
    if !matches!(rtype, "A" | "AAAA" | "MX" | "TXT" | "NS" | "SOA") || !is_dig_name(name) {
        return None;
    }
    args.extend([
        "-t".to_string(),
        rtype.to_string(),
        "-q".to_string(),
        name.to_string(),
    ]);
    Some(args)
}

fn is_dig_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

impl Resolver for Dig {
    fn lookup<'a>(&'a self, name: &'a str, rtype: &'a str) -> BoxFut<'a, Lookup> {
        Box::pin(async move {
            let key = (name.to_ascii_lowercase(), rtype.to_string());
            if let Some(hit) = self.cache.lock().await.get(&key) {
                return hit.clone();
            }
            let answer = self.query(&key.0, rtype).await;
            self.cache.lock().await.insert(key, answer.clone());
            answer
        })
    }
}

fn host_name(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn parse_dig_short(stdout: &str, rtype: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut mx: Vec<(u16, String)> = Vec::new();
    for line in stdout.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        match rtype {
            "A" => {
                if let Ok(ip) = line.parse::<Ipv4Addr>() {
                    out.push(ip.to_string());
                }
            }
            "AAAA" => {
                if let Ok(ip) = line.parse::<Ipv6Addr>() {
                    out.push(ip.to_string());
                }
            }
            "TXT" => {
                if line.starts_with('"') {
                    out.push(unquote_txt(line));
                }
            }
            "SOA" => {
                if let (true, Some((mname, serial))) = (out.is_empty(), parse_soa_short(line)) {
                    out.push(mname);
                    out.push(serial.to_string());
                }
            }
            "MX" => {
                let mut it = line.split_whitespace();
                if let (Some(prio), Some(host)) =
                    (it.next().and_then(|p| p.parse::<u16>().ok()), it.next())
                {
                    let host = host_name(host);
                    if !host.is_empty() {
                        mx.push((prio, host));
                    }
                }
            }
            _ => {
                let name = host_name(line);
                if !name.is_empty()
                    && !name.contains(char::is_whitespace)
                    && name.parse::<IpAddr>().is_err()
                    && !name.ends_with(".arpa")
                {
                    out.push(name);
                }
            }
        }
    }
    if rtype == "MX" {
        mx.sort();
        out = mx.into_iter().map(|(_, h)| h).collect();
    }
    out.dedup();
    out
}

pub(crate) fn parse_soa_short(line: &str) -> Option<(String, u64)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() != 7 {
        return None;
    }
    let serial = fields[2].parse::<u64>().ok()?;
    let mname = host_name(fields[0]);
    if mname.is_empty() || fields[3..].iter().any(|f| f.parse::<u64>().is_err()) {
        return None;
    }
    Some((mname, serial))
}

fn unquote_txt(line: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                let mut digits = String::new();
                while digits.len() < 3 {
                    match chars.peek() {
                        Some(d) if d.is_ascii_digit() => {
                            digits.push(*d);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if digits.is_empty() {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                } else if let (3, Ok(byte)) = (digits.len(), digits.parse::<u8>()) {
                    out.push(byte as char);
                } else {
                    out.push_str(&digits);
                }
            }
            c if quoted => out.push(c),
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Spf {
    Pass,
    Fail,
    SoftFail,
    Neutral,
    NoRecord,
    Multiple,
    Broken(String),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SpfOutcome {
    pub result: Spf,
    pub record: Option<String>,
}

fn is_spf(txt: &str) -> bool {
    let t = txt.trim_start().to_ascii_lowercase();
    t == "v=spf1" || t.starts_with("v=spf1 ")
}

#[derive(Debug, PartialEq)]
enum Term {
    Mechanism {
        qualifier: char,
        name: String,
        arg: Option<String>,
        prefix: Option<u8>,
        prefix6: Option<u8>,
    },
    Redirect(String),
    Modifier,
}

fn parse_term(term: &str) -> Option<Term> {
    let t = term.to_ascii_lowercase();
    if let Some(i) = t.find(|c| c == ':' || c == '/' || c == '=') {
        if t.as_bytes()[i] == b'=' {
            return Some(match &t[..i] {
                "redirect" => Term::Redirect(t[i + 1..].to_string()),
                _ => Term::Modifier,
            });
        }
    }
    let (qualifier, rest) = match t.chars().next()? {
        c @ ('+' | '-' | '~' | '?') => (c, &t[1..]),
        _ => ('+', &t[..]),
    };
    let (head, lengths) = match rest.find('/') {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let (prefix, prefix6) = match lengths {
        None => (None, None),
        Some(l) => match l.strip_prefix("//") {
            Some(six) => (None, Some(six.parse().ok()?)),
            None => match l[1..].split_once("//") {
                Some((four, six)) => (Some(four.parse().ok()?), Some(six.parse().ok()?)),
                None => (Some(l[1..].parse().ok()?), None),
            },
        },
    };
    let (name, arg) = match head.split_once(':') {
        Some((n, a)) => (n, Some(a.to_string())),
        None => (head, None),
    };
    if name.is_empty() {
        return None;
    }
    Some(Term::Mechanism {
        qualifier,
        name: name.to_string(),
        arg,
        prefix,
        prefix6,
    })
}

fn in_cidr(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let p = u32::from(prefix.min(32));
            let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let p = u32::from(prefix.min(128));
            let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

pub(crate) async fn spf_check(r: &dyn Resolver, domain: &str, ip: IpAddr) -> SpfOutcome {
    let lookups = AtomicU32::new(0);
    spf_eval(r, domain.to_ascii_lowercase(), ip, &lookups).await
}

fn spf_eval<'a>(
    r: &'a dyn Resolver,
    domain: String,
    ip: IpAddr,
    lookups: &'a AtomicU32,
) -> BoxFut<'a, SpfOutcome> {
    Box::pin(async move {
        let done = |result: Spf, record: &Option<String>| SpfOutcome {
            result,
            record: record.clone(),
        };
        let txts = match r.lookup(&domain, "TXT").await {
            Lookup::Records(t) => t,
            Lookup::Empty => return done(Spf::NoRecord, &None),
            Lookup::Failed(why) => return done(Spf::Unknown(why), &None),
        };
        let mut records = txts.into_iter().filter(|t| is_spf(t));
        let record = match (records.next(), records.next()) {
            (None, _) => return done(Spf::NoRecord, &None),
            (Some(_), Some(_)) => return done(Spf::Multiple, &None),
            (Some(one), None) => Some(one),
        };
        let text = record.clone().unwrap_or_default();
        let rtype = if ip.is_ipv4() { "A" } else { "AAAA" };
        let full = if ip.is_ipv4() { 32 } else { 128 };
        let spend = || lookups.fetch_add(1, Ordering::Relaxed) < 10;
        let too_many = || Spf::Broken("it needs more than 10 DNS lookups".to_string());

        let mut redirect: Option<String> = None;
        for raw in text.split_whitespace().skip(1) {
            let Some(term) = parse_term(raw) else {
                return done(Spf::Broken(format!("\"{raw}\" is not valid SPF")), &record);
            };
            let (qualifier, name, arg, prefix, prefix6) = match term {
                Term::Modifier => continue,
                Term::Redirect(target) => {
                    redirect = Some(target);
                    continue;
                }
                Term::Mechanism { qualifier, name, arg, prefix, prefix6 } => {
                    (qualifier, name, arg, prefix, prefix6)
                }
            };
            let host_prefix = if ip.is_ipv4() { prefix } else { prefix6 }.unwrap_or(full);
            let target = arg.clone().unwrap_or_else(|| domain.clone());
            let macro_in_target = target.contains('%');
            let matched = match name.as_str() {
                "all" => true,
                "ip4" | "ip6" => {
                    let Some(net) = arg.as_deref().and_then(|a| a.parse::<IpAddr>().ok()) else {
                        return done(Spf::Broken(format!("\"{raw}\" is not valid SPF")), &record);
                    };
                    in_cidr(ip, net, prefix.unwrap_or(full))
                }
                "a" if !macro_in_target => {
                    if !spend() {
                        return done(too_many(), &record);
                    }
                    match r.lookup(&target, rtype).await {
                        Lookup::Records(addrs) => addrs
                            .iter()
                            .filter_map(|a| a.parse::<IpAddr>().ok())
                            .any(|a| in_cidr(ip, a, host_prefix)),
                        Lookup::Empty => false,
                        Lookup::Failed(why) => return done(Spf::Unknown(why), &record),
                    }
                }
                "mx" if !macro_in_target => {
                    if !spend() {
                        return done(too_many(), &record);
                    }
                    let hosts = match r.lookup(&target, "MX").await {
                        Lookup::Records(h) => h,
                        Lookup::Empty => Vec::new(),
                        Lookup::Failed(why) => return done(Spf::Unknown(why), &record),
                    };
                    let mut hit = false;
                    for host in hosts.iter().take(10) {
                        match r.lookup(host, rtype).await {
                            Lookup::Records(addrs) => {
                                if addrs
                                    .iter()
                                    .filter_map(|a| a.parse::<IpAddr>().ok())
                                    .any(|a| in_cidr(ip, a, host_prefix))
                                {
                                    hit = true;
                                    break;
                                }
                            }
                            Lookup::Empty => {}
                            Lookup::Failed(why) => return done(Spf::Unknown(why), &record),
                        }
                    }
                    hit
                }
                "include" if !macro_in_target => {
                    let Some(included) = arg else {
                        return done(Spf::Broken(format!("\"{raw}\" is not valid SPF")), &record);
                    };
                    if !spend() {
                        return done(too_many(), &record);
                    }
                    match spf_eval(r, included.clone(), ip, lookups).await.result {
                        Spf::Pass => true,
                        Spf::Fail | Spf::SoftFail | Spf::Neutral => false,
                        Spf::NoRecord | Spf::Multiple => {
                            return done(
                                Spf::Broken(format!("include:{included} has no usable SPF record")),
                                &record,
                            )
                        }
                        other => return done(other, &record),
                    }
                }
                "a" | "mx" | "include" | "exists" | "ptr" => {
                    if !spend() {
                        return done(too_many(), &record);
                    }
                    false
                }
                _ => return done(Spf::Broken(format!("\"{raw}\" is not valid SPF")), &record),
            };
            if matched {
                let result = match qualifier {
                    '-' => Spf::Fail,
                    '~' => Spf::SoftFail,
                    '?' => Spf::Neutral,
                    _ => Spf::Pass,
                };
                return done(result, &record);
            }
        }
        match redirect {
            Some(target) if !target.contains('%') => {
                if !spend() {
                    return done(too_many(), &record);
                }
                match spf_eval(r, target.clone(), ip, lookups).await.result {
                    Spf::NoRecord | Spf::Multiple => done(
                        Spf::Broken(format!("redirect={target} has no usable SPF record")),
                        &record,
                    ),
                    other => done(other, &record),
                }
            }
            _ => done(Spf::Neutral, &record),
        }
    })
}

fn spf_words(result: &Spf) -> String {
    match result {
        Spf::Pass => "allowed".into(),
        Spf::Fail => "refused, -all".into(),
        Spf::SoftFail => "marked as suspicious, ~all".into(),
        Spf::Neutral => "neither allowed nor refused".into(),
        Spf::NoRecord => "no SPF record".into(),
        Spf::Multiple => "more than one SPF record".into(),
        Spf::Broken(why) | Spf::Unknown(why) => why.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Family {
    V4,
    V6,
}

impl Family {
    fn rtype(self) -> &'static str {
        match self {
            Family::V4 => "A",
            Family::V6 => "AAAA",
        }
    }
}

pub(crate) fn join_names(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut s = names.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        s.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    s
}

fn ipv4_address_item(addrs: &MailAddrs) -> MailCheckItem {
    const ID: &str = "address";
    const LABEL: &str = "Public IPv4 address";
    let Some(p) = addrs.ipv4.as_deref() else {
        return item(ID, LABEL, Status::Fail, "This server's public IPv4 address could not be worked out.");
    };
    let facts = &addrs.facts4;
    let direct = addrs.relayhost.is_empty();
    if let Bind4::ByHand(set) = &addrs.bind4 {
        if set != p && direct && !mail_ip::is_private_v4(set) {
            return item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "A and SPF records publish {p}, but Postfix is set by hand to send from {set} (smtp_bind_address in main.cf), and mail from {set} fails SPF. \
                     Point the panel hostname at {set}, or remove the setting: postconf -X smtp_bind_address && systemctl reload postfix. \
                     The panel does not change a setting made by hand."
                ),
            );
        }
    }
    if let (Some(gone), true) = (addrs.pin4_gone(), direct) {
        return item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "Postfix is still set to send from {gone}, which is no longer an address of this server, so mail sent over IPv4 can stay in the queue. \
                 Save the outgoing mail setting (Settings > Mail): the panel then releases that address. The address A and SPF records publish is {p}."
            ),
        );
    }
    if let Some(foreign) = facts.foreign() {
        return item(
            ID,
            LABEL,
            Status::Warn,
            format!(
                "{p} is on this server, and it is the address the panel writes into A and SPF records. \
                 The panel hostname {} resolves to {foreign}, which is not an address of this server: a proxy stands in front of the panel, or the name still points at another server. \
                 A record that still names {foreign} makes mail from this server fail SPF: run Reconcile on each domain.",
                facts.host
            ),
        );
    }
    match (&addrs.source4, &addrs.bind4) {
        (Ipv4Source::Pin { default }, Bind4::Ours(Some(at))) if direct && at == p => item(
            ID,
            LABEL,
            Status::Ok,
            format!(
                "{p} is on this server, and it is the address A and SPF records publish. \
                 Left alone this server would send from {default}, so Postfix is set to send from {p} (smtp_bind_address)."
            ),
        ),
        (Ipv4Source::Pin { default }, Bind4::ByHand(set)) if direct && set == p => item(
            ID,
            LABEL,
            Status::Ok,
            format!(
                "{p} is on this server, and it is the address A and SPF records publish. \
                 Left alone this server would send from {default}; Postfix is set by hand to send from {p} (smtp_bind_address)."
            ),
        ),
        (Ipv4Source::Pin { default }, _) if direct => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "A and SPF records publish {p}, but this server sends from {default} unless told otherwise, and mail from {default} fails SPF. \
                 Save the outgoing mail setting (Settings > Mail): Postfix is then set to send from {p}."
            ),
        ),
        (Ipv4Source::CannotPin { default, why }, _) if direct => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "A and SPF records publish {p}, but this server sends from {default}, and mail from {default} fails SPF. \
                 Postfix could not be set to send from {p}: {why}. Point the panel hostname at {default}, then run Reconcile on each domain."
            ),
        ),
        _ if facts.on_interface(p) => item(
            ID,
            LABEL,
            Status::Ok,
            format!("{p} is on this server, and it is the address A and SPF records publish."),
        ),
        _ => item(
            ID,
            LABEL,
            Status::Ok,
            format!("{p}. This server has no public address of its own (it is behind NAT), so the panel takes it from the panel hostname."),
        ),
    }
}

fn ipv6_address_item(addrs: &MailAddrs) -> MailCheckItem {
    const ID: &str = "address";
    const LABEL: &str = "Public IPv6 address";
    match (&addrs.ipv6, &addrs.ipv6_missing) {
        (Some(a), _) if addrs.facts.chosen().is_some() => item(
            ID,
            LABEL,
            Status::Ok,
            format!(
                "{a} is on this server and is the IPv6 address chosen under Settings > DNS & SSL > IPv6. Postfix sends over IPv6 from this address only."
            ),
        ),
        (Some(a), _) if addrs.facts.published.is_none() => item(
            ID,
            LABEL,
            Status::Warn,
            format!(
                "{a} is on this server and Postfix sends {} over IPv6 from it, but this server found no AAAA record for the panel hostname {} just now.",
                if addrs.sends_ipv6 { "mail" } else { "the mail of the domains set to IPv6 with \"Use IPv6 anyway\"" },
                addrs.facts.host
            ),
        ),
        (Some(a), _) => item(
            ID,
            LABEL,
            Status::Ok,
            format!(
                "{a} is on this server and is the address the panel hostname {} publishes. Postfix sends over IPv6 from this address only.",
                addrs.facts.host
            ),
        ),
        (None, Some(why)) => item(ID, LABEL, Status::Fail, why.clone()),
        (None, None) => item(ID, LABEL, Status::Fail, "This server has no public IPv6 address."),
    }
}

fn ptr_item(ptr: &Lookup, addr: &str, helo: &str) -> MailCheckItem {
    const ID: &str = "ptr";
    const LABEL: &str = "Reverse DNS (PTR)";
    match ptr {
        Lookup::Records(names) if names.iter().any(|n| n == helo) => item(
            ID,
            LABEL,
            Status::Ok,
            format!("{addr} has the reverse name {helo}, the name Postfix introduces itself with."),
        ),
        Lookup::Records(names) => item(
            ID,
            LABEL,
            Status::Warn,
            format!(
                "{addr} has the reverse name {}, not {helo}. Receivers trust a server more when the two match: \
                 set the reverse DNS of {addr} to {helo} at your hosting provider.",
                join_names(names)
            ),
        ),
        Lookup::Empty => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{addr} has no reverse DNS record. Gmail and others refuse mail from such an address (550 5.7.25). \
                 Set the reverse DNS of {addr} to {helo} at your hosting provider; the panel cannot do that for you."
            ),
        ),
        Lookup::Failed(why) => item(
            ID,
            LABEL,
            Status::Fail,
            format!("The reverse DNS of {addr} could not be looked up: {why}."),
        ),
    }
}

pub(crate) type HeloZone = (String, bool);

fn hosted_aaaa_fix(name: &str, addr: &str, zone: &HeloZone) -> String {
    match zone {
        (zone, false) => format!(
            "Its zone {zone} is on this panel: switch IPv6 on for it (Domains > {zone} > IPv6) to publish {name} AAAA {addr}."
        ),
        (zone, true) => format!(
            "Its zone {zone} is on this panel with IPv6 on: run Reconcile on {zone} if {name} has no AAAA record there. Public DNS can take up to an hour to follow."
        ),
    }
}

fn fcrdns_item(
    forward: &[(String, Lookup)],
    addr: &str,
    helo: &str,
    family: Family,
    helo_zone: Option<&HeloZone>,
) -> MailCheckItem {
    const ID: &str = "fcrdns";
    const LABEL: &str = "Reverse name resolves back";
    let rtype = family.rtype();
    if forward.is_empty() {
        return item(ID, LABEL, Status::Fail, format!("Nothing to check: {addr} has no reverse name."));
    }
    for (name, lookup) in forward {
        if matches!(lookup, Lookup::Records(a) if a.iter().any(|x| x == addr)) {
            return item(ID, LABEL, Status::Ok, format!("{name} resolves back to {addr}."));
        }
    }
    let (name, lookup) = &forward[0];
    let found = match lookup {
        Lookup::Records(a) => format!("it resolves to {}", join_names(a)),
        Lookup::Empty => format!("it has no {rtype} record"),
        Lookup::Failed(why) => format!("the lookup failed: {why}"),
    };
    let or_add = match helo_zone {
        Some(zone) if family == Family::V6 && name == helo => {
            format!(" {}", hosted_aaaa_fix(name, addr, zone))
        }
        _ => format!(", or add the record {name} {rtype} {addr}."),
    };
    let or_add = if or_add.starts_with(',') { or_add } else { format!(".{or_add}") };
    item(
        ID,
        LABEL,
        Status::Fail,
        format!(
            "{name} does not resolve back to {addr} ({found}). Receivers that check this refuse the mail (Gmail: 550 5.7.25). \
             Set the reverse DNS of {addr} to {helo} at your hosting provider{or_add}"
        ),
    )
}

fn helo_item(
    lookup: &Lookup,
    helo: &str,
    addr: &str,
    family: Family,
    helo_zone: Option<&HeloZone>,
) -> MailCheckItem {
    const ID: &str = "helo";
    const LABEL: &str = "HELO name resolves";
    let rtype = family.rtype();
    if let (Some(zone), Family::V6, Lookup::Records(_) | Lookup::Empty) = (helo_zone, family, lookup) {
        if !matches!(lookup, Lookup::Records(a) if a.iter().any(|x| x == addr)) {
            let found = match lookup {
                Lookup::Records(a) => format!("resolves to {}, not {addr}", join_names(a)),
                _ => "has no AAAA record".to_string(),
            };
            return item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "{helo}, the name Postfix introduces itself with, {found}. {}",
                    hosted_aaaa_fix(helo, addr, zone)
                ),
            );
        }
    }
    match lookup {
        Lookup::Records(a) if a.iter().any(|x| x == addr) => {
            item(ID, LABEL, Status::Ok, format!("{helo} resolves to {addr}."))
        }
        Lookup::Records(a) => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{helo}, the name Postfix introduces itself with, resolves to {}, not {addr}. Change its {rtype} record to {addr}.",
                join_names(a)
            ),
        ),
        Lookup::Empty => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{helo}, the name Postfix introduces itself with, has no {rtype} record. Add the record {helo} {rtype} {addr}, \
                 or set a panel hostname that has one (Settings > Panel hostname)."
            ),
        ),
        Lookup::Failed(why) => item(
            ID,
            LABEL,
            Status::Fail,
            format!("{helo} could not be looked up: {why}."),
        ),
    }
}

pub(crate) async fn reverse_dns_items(r: &dyn Resolver, addr: &str, helo: &str) -> Vec<MailCheckItem> {
    let ptr = r.lookup(addr, "PTR").await;
    let mut forward: Vec<(String, Lookup)> = Vec::new();
    if let Lookup::Records(names) = &ptr {
        for name in names.iter().take(3) {
            forward.push((name.clone(), r.lookup(name, "AAAA").await));
        }
    }
    vec![
        ptr_item(&ptr, addr, helo),
        fcrdns_item(&forward, addr, helo, Family::V6, None),
    ]
}

fn spf_sweep_item(
    domains: &[String],
    results: &[(String, Spf)],
    addr: &str,
    held: &[String],
    off: &[String],
    forced: &[String],
) -> MailCheckItem {
    const ID: &str = "spf";
    const LABEL: &str = "SPF covers the address";
    if domains.is_empty() {
        return item(ID, LABEL, Status::Ok, "No mail domains yet.");
    }
    let mut refused: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for d in domains {
        match results.iter().find(|(name, _)| name == d).map(|(_, r)| r) {
            Some(Spf::Pass) => {}
            Some(Spf::NoRecord) | Some(Spf::Unknown(_)) | None => unknown.push(d.clone()),
            Some(_) => refused.push(d.clone()),
        }
    }
    if !refused.is_empty() {
        let those = if refused.len() == 1 { "that domain" } else { "those domains" };
        if refused
            .iter()
            .all(|d| forced.contains(d) || held.contains(d) || off.contains(d))
        {
            let (anyway, rest): (Vec<String>, Vec<String>) =
                refused.iter().cloned().partition(|d| forced.contains(d));
            let (switched_off, spf_held): (Vec<String>, Vec<String>) =
                rest.into_iter().partition(|d| off.contains(d));
            let mut said: Vec<String> = Vec::new();
            if !anyway.is_empty() {
                let (that, its) = if anyway.len() == 1 {
                    ("that domain is", "its")
                } else {
                    ("those domains are", "their")
                };
                said.push(format!(
                    "The SPF record of {} does not allow mail from {addr}, but {that} set to IPv6 with \"Use IPv6 anyway\", so Postfix sends {its} mail from it all the same and receivers may refuse it. \
                     Run the DNS check of {} for the record to publish.",
                    join_names(&anyway),
                    if anyway.len() == 1 { "that domain" } else { "those domains" },
                ));
            }
            if !spf_held.is_empty() {
                let those = if spf_held.len() == 1 { "that domain" } else { "those domains" };
                said.push(format!(
                    "The SPF record of {} does not allow mail from {addr}. Until it does, Postfix sends mail from {those} over IPv4 only. \
                     Run the DNS check of {those} for the record to publish.",
                    join_names(&spf_held),
                ));
            }
            if !switched_off.is_empty() {
                let (its, record, does) = if switched_off.len() == 1 {
                    ("its", "its SPF record", "does")
                } else {
                    ("their", "their SPF records", "do")
                };
                said.push(format!(
                    "IPv6 is off for {} under Domains, so {record} {does} not allow mail from {addr} and Postfix sends {its} mail over IPv4 only.",
                    join_names(&switched_off),
                ));
            }
            return item(ID, LABEL, Status::Warn, said.join(" "));
        }
        return item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "The SPF record of {} does not allow mail from {addr}, so receivers refuse or distrust it. \
                 Run the DNS check of {those} for the record to publish.",
                join_names(&refused),
            ),
        );
    }
    if !unknown.is_empty() {
        return item(
            ID,
            LABEL,
            Status::Warn,
            format!(
                "No SPF record could be read for {}. Run the DNS check of {} to see why.",
                join_names(&unknown),
                if unknown.len() == 1 { "that domain" } else { "those domains" }
            ),
        );
    }
    item(
        ID,
        LABEL,
        Status::Ok,
        format!(
            "The SPF record of {} allows mail from {addr}.",
            if domains.len() == 1 {
                domains[0].clone()
            } else {
                format!("all {} mail domains", domains.len())
            }
        ),
    )
}

pub(crate) async fn spf_sweep(r: &dyn Resolver, domains: &[String], ip: IpAddr) -> Vec<(String, Spf)> {
    let mut results: Vec<(String, Spf)> = Vec::new();
    let mut stream = futures::stream::iter(domains.iter().cloned())
        .map(|d| async move {
            let result = spf_check(r, &d, ip).await.result;
            (d, result)
        })
        .buffer_unordered(6);
    let deadline = tokio::time::sleep(SPF_SWEEP_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            next = stream.next() => match next {
                Some(pair) => results.push(pair),
                None => break,
            },
            _ = &mut deadline => break,
        }
    }
    results
}

#[derive(Default)]
pub(crate) struct FamilyCtx<'a> {
    pub held: &'a [String],
    pub off: &'a [String],
    pub forced: &'a [String],
    pub helo_zone: Option<&'a HeloZone>,
    pub relay: Option<&'a str>,
}

fn relay_item(addr: &str, relay: &str) -> MailCheckItem {
    item(
        "relay",
        "Reverse DNS and SPF",
        Status::Ok,
        format!(
            "Not needed for {addr}: outgoing mail is handed to {relay}, so receivers look at the address of {relay}, not at this one. \
             The SPF record of each mail domain must allow {relay}."
        ),
    )
}

async fn family_check(
    r: &dyn Resolver,
    family: Family,
    address: Option<String>,
    address_item: MailCheckItem,
    helo: &str,
    domains: &Result<Vec<String>, String>,
    ctx: &FamilyCtx<'_>,
) -> MailIpFamilyCheck {
    let mut checks = vec![address_item];
    if let (Some(addr), Some(relay)) = (address.as_deref(), ctx.relay) {
        checks.push(relay_item(addr, relay));
    } else if let Some(addr) = address.as_deref() {
        let ptr = r.lookup(addr, "PTR").await;
        let mut forward: Vec<(String, Lookup)> = Vec::new();
        if let Lookup::Records(names) = &ptr {
            for name in names.iter().take(3) {
                forward.push((name.clone(), r.lookup(name, family.rtype()).await));
            }
        }
        checks.push(ptr_item(&ptr, addr, helo));
        checks.push(fcrdns_item(&forward, addr, helo, family, ctx.helo_zone));
        checks.push(helo_item(&r.lookup(helo, family.rtype()).await, helo, addr, family, ctx.helo_zone));
        checks.push(match (domains, addr.parse::<IpAddr>()) {
            (Ok(domains), Ok(ip)) => {
                let results = spf_sweep(r, domains, ip).await;
                spf_sweep_item(domains, &results, addr, ctx.held, ctx.off, ctx.forced)
            }
            (Err(why), _) => item(
                "spf",
                "SPF covers the address",
                Status::Warn,
                format!("The mail domains could not be read: {why}."),
            ),
            (_, Err(_)) => item("spf", "SPF covers the address", Status::Warn, "Not checked."),
        });
    }
    let ready = is_ready(address.as_deref(), &checks);
    MailIpFamilyCheck { address, ready, checks }
}

async fn bounded_family_check(
    r: &dyn Resolver,
    family: Family,
    address: Option<String>,
    address_item: MailCheckItem,
    helo: &str,
    domains: &Result<Vec<String>, String>,
    ctx: &FamilyCtx<'_>,
) -> MailIpFamilyCheck {
    let run = family_check(r, family, address.clone(), address_item.clone(), helo, domains, ctx);
    match tokio::time::timeout(CHECK_TIMEOUT, run).await {
        Ok(check) => check,
        Err(_) => MailIpFamilyCheck {
            address,
            ready: false,
            checks: vec![
                address_item,
                item("dns", "DNS lookups", Status::Fail, "The lookups took too long. Try again in a moment."),
            ],
        },
    }
}

async fn mail_domain_names(state: &AppState) -> Result<Vec<String>, String> {
    let mut conn = mail_conn(state).await.map_err(|e| e.to_string())?;
    conn.query("SELECT name FROM virtual_domains ORDER BY name")
        .await
        .map_err(|e| e.to_string())
}

async fn forced_domain_names(state: &AppState) -> Vec<String> {
    let Ok(mut conn) = mail_conn(state).await else {
        return Vec::new();
    };
    let rows: Vec<(String, String, u8)> = match conn
        .query("SELECT name, ip_preference, ip_forced FROM virtual_domains ORDER BY name")
        .await
    {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.into_iter()
        .filter(|(_, pref, forced)| {
            *forced != 0 && mail_ip::Preference::from_db(pref) == mail_ip::Preference::Ipv6
        })
        .map(|(name, _, _)| name)
        .collect()
}

fn zone_of<'a, T>(zones: &'a BTreeMap<String, T>, name: &str) -> Option<(String, &'a T)> {
    let mut name = name.trim_end_matches('.').to_ascii_lowercase();
    loop {
        if let Some(z) = zones.get(&name) {
            return Some((name, z));
        }
        let (_, parent) = name.split_once('.')?;
        name = parent.to_string();
    }
}

fn switched_off_zone(zones: &BTreeMap<String, ZoneIpv6>, helo: &str) -> Option<String> {
    zone_of(zones, helo)
        .filter(|(_, z)| z.stored == Some(false))
        .map(|(name, _)| name)
}

async fn zone_states(state: &AppState) -> Option<BTreeMap<String, ZoneIpv6>> {
    let own_v6 = crate::handlers::dns::own_ipv6s_quick(&state.panel_db).await;
    crate::handlers::dns::zone_ipv6_states(state, &own_v6).await.ok()
}

pub(crate) async fn helo_zone(state: &AppState, helo: &str) -> Option<HeloZone> {
    let zones = zone_states(state).await?;
    zone_of(&zones, helo).map(|(name, z)| (name, z.enabled))
}

pub(crate) async fn helo_zone_switched_off(state: &AppState, helo: &str) -> Option<String> {
    switched_off_zone(&zone_states(state).await?, helo)
}

fn off_held(addrs: &MailAddrs) -> &[String] {
    if addrs.has_ipv4 {
        &addrs.ipv6_off
    } else {
        &[]
    }
}

pub(crate) async fn ipv6_check(state: &AppState, addrs: &MailAddrs, dig: &Dig) -> MailIpFamilyCheck {
    let forced = forced_domain_names(state).await;
    ipv6_check_excusing(state, addrs, dig, &forced).await
}

pub(crate) async fn ipv6_check_excusing(
    state: &AppState,
    addrs: &MailAddrs,
    dig: &Dig,
    forced: &[String],
) -> MailIpFamilyCheck {
    let domains = mail_domain_names(state).await;
    let helo_zone = helo_zone(state, &addrs.helo).await;
    let ctx = FamilyCtx {
        held: &addrs.held,
        off: off_held(addrs),
        forced,
        helo_zone: helo_zone.as_ref(),
        relay: None,
    };
    bounded_family_check(
        dig,
        Family::V6,
        addrs.ipv6.clone(),
        ipv6_address_item(addrs),
        &addrs.helo,
        &domains,
        &ctx,
    )
    .await
}

pub async fn ip_check(State(state): State<AppState>) -> AgentResult<Json<MailIpCheck>> {
    let addrs = mail_ip::mail_addrs(&state).await;
    let domains = mail_domain_names(&state).await;
    let v4_item = ipv4_address_item(&addrs);
    let dig = Dig::default();
    let helo_zone = helo_zone(&state, &addrs.helo).await;
    let forced = forced_domain_names(&state).await;
    let v6_ctx = FamilyCtx {
        held: &addrs.held,
        off: off_held(&addrs),
        forced: &forced,
        helo_zone: helo_zone.as_ref(),
        relay: None,
    };
    let v4_ctx = FamilyCtx { relay: relay_of(&addrs), ..FamilyCtx::default() };
    let (ipv4, ipv6) = tokio::join!(
        bounded_family_check(&dig, Family::V4, addrs.ipv4.clone(), v4_item, &addrs.helo, &domains, &v4_ctx),
        bounded_family_check(
            &dig,
            Family::V6,
            addrs.ipv6.clone(),
            ipv6_address_item(&addrs),
            &addrs.helo,
            &domains,
            &v6_ctx,
        ),
    );
    Ok(Json(MailIpCheck {
        helo_host: addrs.helo,
        ipv4,
        ipv6,
    }))
}

fn relay_of(addrs: &MailAddrs) -> Option<&str> {
    Some(addrs.relayhost.trim()).filter(|r| !r.is_empty())
}

async fn receives_ipv4_only() -> bool {
    let out = crate::exec::run("postconf", ["-h", "inet_protocols"]).await;
    out.is_ok_and(|out| ipv4_only(&out.stdout))
}

fn ipv4_only(inet_protocols: &str) -> bool {
    let mut names = inet_protocols.split([',', ' ', '\t', '\n']).filter(|p| !p.is_empty()).peekable();
    names.peek().is_some() && names.all(|p| p.eq_ignore_ascii_case("ipv4"))
}

struct DomainCtx<'a> {
    domain: &'a str,
    own_ipv4s: &'a [String],
    zones: &'a [String],
    relay: Option<&'a str>,
    ipv4_only: bool,
    ipv4: Option<&'a str>,
    ipv6: Option<&'a str>,
    own_ipv6s: &'a [String],
    zone_ns: Option<&'a [String]>,
    parent_zone: Option<&'a str>,
    dkim_key: Option<&'a str>,
    foreign_v4: Option<&'a str>,
    ipv6_route: Option<Ipv6Route>,
    ipv6_off: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ipv6Route {
    Held,
    Forced,
    Free,
}

impl DomainCtx<'_> {
    fn records_v6(&self) -> Option<&str> {
        self.ipv6.filter(|_| !self.ipv6_off)
    }

    fn fix(&self, managed: bool, record: &str) -> String {
        let d = self.domain;
        if managed {
            format!(
                "Run Reconcile on {d} (Domains > {d}) to set it: {record}. Public DNS can take up to an hour to follow."
            )
        } else if let Some(parent) = self.parent_zone {
            format!("Add this record in the zone {parent} (Domains > {parent}): {record}")
        } else {
            format!("Add this record where the DNS of {d} is hosted: {record}")
        }
    }

    fn is_here(&self, host: &str) -> bool {
        let within = |zone: &str| host == zone || host.ends_with(&format!(".{zone}"));
        within(self.domain) || self.zones.iter().any(|z| within(z))
    }

    fn fix_host(&self, managed: bool, host: &str, record: &str) -> String {
        let within = |zone: &str| host == zone || host.ends_with(&format!(".{zone}"));
        if within(self.domain) {
            return self.fix(managed, record);
        }
        match self.zones.iter().filter(|z| within(z)).max_by_key(|z| z.len()) {
            Some(zone) => format!("Set this record in the zone {zone} (Domains > {zone}): {record}"),
            None => self.fix(managed, record),
        }
    }

    fn received_elsewhere(&self, host: &str) -> String {
        let d = self.domain;
        format!(
            "Mail for {d} is received by {host}, not by this server. If that is what you want, there is nothing to change. \
             To receive it here, change the MX record of {d} to mail.{d}."
        )
    }

    fn remove_at(&self, managed: bool) -> String {
        let d = self.domain;
        if managed {
            format!("under Domains > {d} > DNS records")
        } else if let Some(parent) = self.parent_zone {
            format!("under Domains > {parent} > DNS records")
        } else {
            format!("where the DNS of {d} is hosted")
        }
    }
}

fn mx_item(mx: &Lookup, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "mx";
    const LABEL: &str = "MX record";
    let d = c.domain;
    match mx {
        Lookup::Records(hosts) => item(ID, LABEL, Status::Ok, format!("Mail for {d} goes to {}.", join_names(hosts))),
        Lookup::Empty => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{d} has no MX record, so other servers do not know where to deliver its mail. {}",
                c.fix(managed, &format!("{d} MX 10 mail.{d}"))
            ),
        ),
        Lookup::Failed(why) => item(ID, LABEL, Status::Fail, format!("The MX record of {d} could not be looked up: {why}.")),
    }
}

fn a_item(a: &Lookup, host: &str, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "a";
    const LABEL: &str = "Mail host A record";
    let Some(v4) = c.ipv4 else {
        return item(ID, LABEL, Status::Warn, "Not checked: this server's IPv4 address is not known.");
    };
    let record = format!("{host} A {v4}");
    match a {
        Lookup::Records(addrs) if addrs.iter().any(|x| x == v4) => {
            item(ID, LABEL, Status::Ok, format!("{host} resolves to {v4}, this server."))
        }
        Lookup::Records(addrs) if addrs.iter().any(|x| c.own_ipv4s.contains(x)) => {
            item(ID, LABEL, Status::Ok, format!("{host} resolves to {}, this server.", join_names(addrs)))
        }
        Lookup::Records(_) | Lookup::Empty if !c.is_here(host) => {
            item(ID, LABEL, Status::Warn, c.received_elsewhere(host))
        }
        Lookup::Records(addrs) => {
            let whose = match c.foreign_v4 {
                Some(foreign) if addrs.iter().any(|x| x == foreign) => {
                    ", the address the panel hostname has, and that is not this server"
                }
                _ => ", not to this server",
            };
            item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "{host} resolves to {}{whose} ({v4}): mail for {} is delivered somewhere else. {}",
                    join_names(addrs),
                    c.domain,
                    c.fix_host(managed, host, &record)
                ),
            )
        }
        Lookup::Empty => item(
            ID,
            LABEL,
            Status::Fail,
            format!("{host} has no A record, so mail for {} cannot be delivered. {}", c.domain, c.fix_host(managed, host, &record)),
        ),
        Lookup::Failed(why) => item(ID, LABEL, Status::Fail, format!("{host} could not be looked up: {why}.")),
    }
}

fn aaaa_item(aaaa: &Lookup, host: &str, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "aaaa";
    const LABEL: &str = "Mail host AAAA record";
    match aaaa {
        Lookup::Records(addrs) => {
            if let Some(mine) = addrs
                .iter()
                .find(|a| Some(a.as_str()) == c.ipv6 || c.own_ipv6s.contains(*a))
            {
                if c.ipv4_only {
                    return item(
                        ID,
                        LABEL,
                        Status::Warn,
                        format!(
                            "{host} resolves to {mine}, this server, but Postfix here takes mail over IPv4 only (inet_protocols in main.cf), \
                             so senders that try IPv6 first have to try again over IPv4. \
                             To receive over IPv6 too: postconf -e 'inet_protocols = all' && systemctl restart postfix."
                        ),
                    );
                }
                return item(ID, LABEL, Status::Ok, format!("{host} resolves to {mine}, this server."));
            }
            let found = join_names(addrs);
            match c.records_v6() {
                Some(v6) if managed => item(
                    ID,
                    LABEL,
                    Status::Fail,
                    format!(
                        "{host} has an AAAA record for {found}, which is not this server ({v6}): senders that try IPv6 first cannot deliver. \
                         Remove it {}, then run Reconcile on {}: with IPv6 on it adds {host} AAAA {v6}.",
                        c.remove_at(managed),
                        c.domain
                    ),
                ),
                Some(v6) => item(
                    ID,
                    LABEL,
                    Status::Fail,
                    format!(
                        "{host} has an AAAA record for {found}, which is not this server ({v6}): senders that try IPv6 first cannot deliver. {}",
                        c.fix(managed, &format!("{host} AAAA {v6}"))
                    ),
                ),
                None => item(
                    ID,
                    LABEL,
                    Status::Fail,
                    format!(
                        "{host} has an AAAA record for {found}, but that is not an address of this server: senders that try IPv6 first cannot deliver. Remove it {}.",
                        c.remove_at(managed)
                    ),
                ),
            }
        }
        Lookup::Empty => match c.records_v6() {
            Some(v6) => item(
                ID,
                LABEL,
                Status::Warn,
                format!(
                    "{host} has no AAAA record, so mail reaches this server over IPv4 only. {}",
                    c.fix(managed, &format!("{host} AAAA {v6}"))
                ),
            ),
            None if c.ipv6_off => item(
                ID,
                LABEL,
                Status::Ok,
                format!(
                    "No AAAA record: IPv6 is off for {} (Domains > {} > IPv6), so mail reaches this server over IPv4.",
                    c.domain, c.domain
                ),
            ),
            None => item(
                ID,
                LABEL,
                Status::Ok,
                "No AAAA record, and none is needed: this server does not use IPv6 for mail.",
            ),
        },
        Lookup::Failed(why) => item(ID, LABEL, Status::Warn, format!("{host} could not be looked up: {why}.")),
    }
}

fn spf_item(v4: Option<&SpfOutcome>, v6: Option<&SpfOutcome>, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "spf";
    const LABEL: &str = "SPF record";
    let d = c.domain;
    let wanted = crate::handlers::dns::format_spf(c.ipv4, c.records_v6());
    let record = format!("{d} TXT {wanted}");
    let Some(first) = v4.or(v6) else {
        return item(ID, LABEL, Status::Warn, "Not checked: this server's addresses are not known.");
    };
    let found = first.record.clone().unwrap_or_default();
    match &first.result {
        Spf::NoRecord => {
            return item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "{d} has no SPF record, so receivers cannot tell that this server may send its mail. {}",
                    c.fix(managed, &record)
                ),
            )
        }
        Spf::Multiple => {
            return item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "{d} has more than one SPF record, and receivers then use none of them. Keep one ({wanted}) and remove the others {}.",
                    c.remove_at(managed)
                ),
            )
        }
        Spf::Unknown(why) => {
            return item(ID, LABEL, Status::Warn, format!("The SPF record of {d} could not be checked: {why}."))
        }
        Spf::Broken(why) => {
            return item(
                ID,
                LABEL,
                Status::Fail,
                format!(
                    "Receivers cannot use the SPF record of {d} (\"{found}\"): {why}. Correct it {}. A record that works: {record}",
                    c.remove_at(managed)
                ),
            )
        }
        _ => {}
    }
    if let Some(relay) = c.relay {
        let own = |term: &str| {
            term.strip_prefix("ip4:").or(term.strip_prefix("ip6:")).is_some_and(|ip| {
                Some(ip) == c.ipv4 || Some(ip) == c.ipv6 || c.own_ipv4s.iter().chain(c.own_ipv6s).any(|o| o == ip)
            })
        };
        let names_others = found
            .split_whitespace()
            .map(|t| t.trim_start_matches('+').to_ascii_lowercase())
            .any(|t| {
                let other = ["include:", "redirect=", "exists:", "a:", "ip4:", "ip6:"].iter().any(|k| t.starts_with(k));
                other && !own(&t)
            });
        return if names_others {
            item(
                ID,
                LABEL,
                Status::Ok,
                format!("\"{found}\". Outgoing mail is handed to {relay}, so this record must allow {relay}: check that it does."),
            )
        } else {
            item(
                ID,
                LABEL,
                Status::Warn,
                format!(
                    "Outgoing mail is handed to {relay}, and receivers check the address of {relay}, but the SPF record of {d} (\"{found}\") names only this server. \
                     Add the SPF entry your mail relay gives you (it often starts with include:) {}.",
                    c.remove_at(managed)
                ),
            )
        };
    }
    for (outcome, addr) in [(v4, c.ipv4), (v6, c.records_v6())] {
        let (Some(outcome), Some(addr)) = (outcome, addr) else { continue };
        match &outcome.result {
            Spf::Pass => {}
            Spf::Unknown(why) => {
                return item(ID, LABEL, Status::Warn, format!("The SPF record of {d} could not be checked for {addr}: {why}."))
            }
            other => {
                let names_foreign = c
                    .foreign_v4
                    .filter(|f| found.split_whitespace().any(|term| term.strip_prefix("ip4:") == Some(*f)));
                let whose = match names_foreign {
                    Some(f) => format!(
                        " It names {f}, the address the panel hostname has, and that is not this server."
                    ),
                    None => String::new(),
                };
                return item(
                    ID,
                    LABEL,
                    Status::Fail,
                    format!(
                        "The SPF record of {d} (\"{found}\") does not allow mail from {addr} ({}).{whose} {}",
                        spf_words(other),
                        c.fix(managed, &record)
                    ),
                )
            }
        }
    }
    let allowed: Vec<&str> = [c.ipv4, c.records_v6()].into_iter().flatten().collect();
    item(ID, LABEL, Status::Ok, format!("\"{found}\" allows mail from {}.", allowed.join(" and ")))
}

fn ipv6_route_item(spf6: Option<&SpfOutcome>, c: &DomainCtx<'_>) -> Option<MailCheckItem> {
    const ID: &str = "ipv6";
    const LABEL: &str = "Outgoing mail over IPv6";
    const SAVE: &str = "save the outgoing mail setting again (Settings > Mail)";
    if c.relay.is_some() {
        return None;
    }
    let (d, v6) = (c.domain, c.ipv6?);
    let result = spf6.map(|o| &o.result);
    let allowed = matches!(result, Some(Spf::Pass) | Some(Spf::NoRecord));
    let unknown = matches!(result, Some(Spf::Unknown(_)) | None);
    let switch = format!("Domains > {d} > IPv6");
    let detail = match c.ipv6_route? {
        Ipv6Route::Held if c.ipv6_off => format!(
            "Mail from {d} goes out over IPv4 only: IPv6 is off for {d} ({switch}), so its SPF record does not allow mail from {v6}. \
             Switch IPv6 on for {d} to send its mail over IPv6 too."
        ),
        Ipv6Route::Forced if c.ipv6_off && !allowed && !unknown => format!(
            "{d} is set to IPv6 with \"Use IPv6 anyway\", so its mail goes out over IPv6 although IPv6 is off for {d} and its SPF record does not allow mail from {v6}. \
             Switch IPv6 on for {d} ({switch}), or choose another protocol for the domain."
        ),
        Ipv6Route::Free if c.ipv6_off && !allowed && !unknown => format!(
            "IPv6 is off for {d} ({switch}), so its SPF record does not allow mail from {v6}, and Postfix does not keep its mail on IPv4 yet: {SAVE}. \
             Switch IPv6 on for {d} to send its mail over IPv6."
        ),
        Ipv6Route::Held if allowed => format!(
            "Mail from {d} still goes out over IPv4 only: when Postfix was last set up, its SPF record did not allow mail from {v6}. \
             Nothing stands in the way now: {SAVE} and {d} can use IPv6 like the other domains."
        ),
        Ipv6Route::Held if unknown => format!(
            "Mail from {d} goes out over IPv4 only: its SPF record is not known to allow mail from {v6}, and it could not be looked up just now. \
             It is looked up again when the outgoing mail setting is saved (Settings > Mail) and when the panel's agent starts."
        ),
        Ipv6Route::Held => format!(
            "Mail from {d} goes out over IPv4 only, because its SPF record does not allow mail from {v6}. \
             Publish the SPF record shown above, then {SAVE}."
        ),
        Ipv6Route::Forced if !allowed && !unknown => format!(
            "{d} is set to IPv6 with \"Use IPv6 anyway\", so its mail goes out over IPv6 although its SPF record does not allow mail from {v6}. \
             Publish the SPF record shown above, or choose another protocol for the domain."
        ),
        Ipv6Route::Free if !allowed && !unknown => format!(
            "The SPF record of {d} does not allow mail from {v6}, and Postfix does not keep its mail on IPv4 yet. \
             Publish the SPF record shown above, or {SAVE}: until the record is right, {d} is then sent over IPv4 only."
        ),
        _ => return None,
    };
    Some(item(ID, LABEL, Status::Warn, detail))
}

fn dkim_public_key(txt: &str) -> Option<String> {
    txt.split(';')
        .filter_map(|tag| tag.split_once('='))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("p"))
        .map(|(_, v)| v.chars().filter(|c| !c.is_whitespace()).collect())
}

fn dkim_item(txt: &Lookup, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "dkim";
    const LABEL: &str = "DKIM record";
    let d = c.domain;
    let name = format!("{DKIM_SELECTOR}._domainkey.{d}");
    let Some(key) = c.dkim_key else {
        return item(
            ID,
            LABEL,
            Status::Fail,
            format!("This server has no DKIM key for {d} (/var/lib/rspamd/dkim/{d}.{DKIM_SELECTOR}.key), so its mail goes out unsigned."),
        );
    };
    let record = format!("{name} TXT \"v=DKIM1; k=rsa; p={key}\"");
    match txt {
        Lookup::Records(txts) => {
            let keys: Vec<String> = txts.iter().filter_map(|t| dkim_public_key(t)).collect();
            if keys.iter().any(|k| k == key) {
                item(ID, LABEL, Status::Ok, format!("{name} publishes the key this server signs with."))
            } else {
                item(
                    ID,
                    LABEL,
                    Status::Fail,
                    format!(
                        "{name} does not publish the key this server signs with, so receivers reject the signature. {}",
                        c.fix(managed, &record)
                    ),
                )
            }
        }
        Lookup::Empty => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{name} has no DKIM record, so receivers cannot verify this server's signature. {}",
                c.fix(managed, &record)
            ),
        ),
        Lookup::Failed(why) => item(ID, LABEL, Status::Warn, format!("{name} could not be looked up: {why}.")),
    }
}

fn dmarc_item(txt: &Lookup, c: &DomainCtx<'_>, managed: bool) -> MailCheckItem {
    const ID: &str = "dmarc";
    const LABEL: &str = "DMARC record";
    let d = c.domain;
    let name = format!("_dmarc.{d}");
    let record = format!("{name} TXT \"v=DMARC1; p=none; rua=mailto:postmaster@{d}\"");
    let found: Vec<&String> = match txt {
        Lookup::Records(txts) => txts
            .iter()
            .filter(|t| t.trim_start().to_ascii_lowercase().starts_with("v=dmarc1"))
            .collect(),
        Lookup::Empty => Vec::new(),
        Lookup::Failed(why) => {
            return item(ID, LABEL, Status::Warn, format!("{name} could not be looked up: {why}."))
        }
    };
    match found.as_slice() {
        [one] => item(ID, LABEL, Status::Ok, format!("\"{one}\"")),
        [] => item(
            ID,
            LABEL,
            Status::Warn,
            format!(
                "{d} has no DMARC record. Gmail and Yahoo expect one from anyone who sends them much mail. {}",
                c.fix(managed, &record)
            ),
        ),
        _ => item(
            ID,
            LABEL,
            Status::Fail,
            format!(
                "{name} has more than one DMARC record, and receivers then use none of them. Keep one and remove the others {}.",
                c.remove_at(managed)
            ),
        ),
    }
}

async fn domain_checks(r: &dyn Resolver, c: &DomainCtx<'_>) -> (bool, Vec<MailCheckItem>) {
    let d = c.domain;
    let mut checks: Vec<MailCheckItem> = Vec::new();

    let mut managed = false;
    if let Some(local) = c.zone_ns {
        managed = true;
        if let Lookup::Records(public) = r.lookup(d, "NS").await {
            if !public.iter().any(|ns| local.contains(ns)) {
                managed = false;
                checks.push(item(
                    "ns",
                    "Name servers",
                    Status::Warn,
                    format!(
                        "{d} is a zone in this panel, but its name servers are {}, not {}. The internet does not see the records kept here: \
                         set them where the DNS of {d} is hosted, or point the domain at this server's name servers at the registrar.",
                        join_names(&public),
                        if local.is_empty() { "this server's".to_string() } else { join_names(local) }
                    ),
                ));
            }
        }
    }

    let mail_host = format!("mail.{d}");
    let dkim_name = format!("{DKIM_SELECTOR}._domainkey.{d}");
    let dmarc_name = format!("_dmarc.{d}");
    let mx = r.lookup(d, "MX").await;
    let host = match &mx {
        Lookup::Records(hosts) if !hosts.is_empty() => hosts[0].clone(),
        _ => mail_host,
    };
    let v4 = c.ipv4.and_then(|a| a.parse::<IpAddr>().ok());
    let v6 = c.ipv6.and_then(|a| a.parse::<IpAddr>().ok());
    let (a, aaaa, spf4, spf6, dkim, dmarc) = tokio::join!(
        r.lookup(&host, "A"),
        r.lookup(&host, "AAAA"),
        async {
            match v4 {
                Some(ip) => Some(spf_check(r, d, ip).await),
                None => None,
            }
        },
        async {
            match v6 {
                Some(ip) => Some(spf_check(r, d, ip).await),
                None => None,
            }
        },
        r.lookup(&dkim_name, "TXT"),
        r.lookup(&dmarc_name, "TXT"),
    );

    checks.push(mx_item(&mx, c, managed));
    checks.push(a_item(&a, &host, c, managed));
    let ours = |x: &String| c.own_ipv6s.contains(x) || Some(x.as_str()) == c.ipv6;
    let aaaa_here = matches!(&aaaa, Lookup::Records(found) if found.iter().any(ours));
    if c.is_here(&host) || aaaa_here {
        checks.push(aaaa_item(&aaaa, &host, c, managed));
    }
    checks.push(spf_item(spf4.as_ref(), spf6.as_ref().filter(|_| !c.ipv6_off), c, managed));
    checks.extend(ipv6_route_item(spf6.as_ref(), c));
    checks.push(dkim_item(&dkim, c, managed));
    checks.push(dmarc_item(&dmarc, c, managed));
    (managed, checks)
}

pub async fn domain_dns_check(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> AgentResult<Json<MailDomainDnsCheck>> {
    let domain = name.trim().trim_end_matches('.').to_lowercase();
    let mut conn = mail_conn(&state).await?;
    let known: Option<(String, u8)> = conn
        .exec_first(
            "SELECT ip_preference, ip_forced FROM virtual_domains WHERE name = ?",
            (&domain,),
        )
        .await?;
    drop(conn);
    let Some((preference, forced)) = known else {
        return Err(AgentError::NotFound);
    };

    let addrs = mail_ip::mail_addrs(&state).await;
    let ipv6_route = addrs.sends_ipv6.then(|| {
        if forced != 0 && mail_ip::Preference::from_db(&preference) == mail_ip::Preference::Ipv6 {
            Ipv6Route::Forced
        } else if addrs.held.contains(&domain) {
            Ipv6Route::Held
        } else {
            Ipv6Route::Free
        }
    });
    let zone_ns = crate::handlers::dns::zone_ns(&state, &domain).await;
    let parent_zone = match zone_ns {
        Some(_) => None,
        None => crate::handlers::dns::find_enclosing_zone(&state, &domain)
            .await
            .map(|(zone, _)| zone),
    };
    let dkim_key = crate::handlers::dns::read_dkim_pubkey(&domain).await.ok();
    let ipv6_off = match zone_ns {
        Some(_) => {
            let own_v6 = crate::handlers::dns::own_ipv6s_quick(&state.panel_db).await;
            crate::handlers::dns::zone_ipv6_states(&state, &own_v6)
                .await
                .ok()
                .and_then(|zones| zones.get(&domain).map(|z| !z.enabled))
                .unwrap_or(false)
        }
        None => false,
    };
    let own_ipv4s: Vec<String> = addrs
        .facts4
        .interfaces
        .iter()
        .map(|(_, a)| a.clone())
        .filter(|a| crate::server_ip::is_public_v4(a))
        .collect();
    let zones = crate::handlers::dns::list_zone_names(&state).await.unwrap_or_default();
    let ctx = DomainCtx {
        domain: &domain,
        own_ipv4s: &own_ipv4s,
        zones: &zones,
        relay: relay_of(&addrs),
        ipv4_only: receives_ipv4_only().await,
        ipv4: addrs.ipv4.as_deref(),
        ipv6: addrs.ipv6.as_deref(),
        own_ipv6s: &addrs.facts.on_interfaces,
        zone_ns: zone_ns.as_deref(),
        parent_zone: parent_zone.as_deref(),
        dkim_key: dkim_key.as_deref(),
        foreign_v4: addrs.facts4.foreign(),
        ipv6_route,
        ipv6_off,
    };
    let dig = Dig::default();
    let (managed, checks) = match tokio::time::timeout(CHECK_TIMEOUT, domain_checks(&dig, &ctx)).await {
        Ok(done) => done,
        Err(_) => (
            zone_ns.is_some(),
            vec![item("dns", "DNS lookups", Status::Fail, "The lookups took too long. Try again in a moment.")],
        ),
    };
    Ok(Json(MailDomainDnsCheck {
        domain,
        managed,
        checks,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_ip::{Ipv4Facts, Ipv6Facts};

    #[derive(Default)]
    struct Table(HashMap<(String, String), Lookup>);

    impl Table {
        fn with(mut self, name: &str, rtype: &str, records: &[&str]) -> Self {
            self.0.insert(
                (name.to_string(), rtype.to_string()),
                Lookup::Records(records.iter().map(|s| s.to_string()).collect()),
            );
            self
        }
        fn failing(mut self, name: &str, rtype: &str) -> Self {
            self.0.insert(
                (name.to_string(), rtype.to_string()),
                Lookup::Failed("no resolver".to_string()),
            );
            self
        }
    }

    impl Resolver for Table {
        fn lookup<'a>(&'a self, name: &'a str, rtype: &'a str) -> BoxFut<'a, Lookup> {
            let answer = self
                .0
                .get(&(name.to_ascii_lowercase(), rtype.to_string()))
                .cloned()
                .unwrap_or(Lookup::Empty);
            Box::pin(async move { answer })
        }
    }

    const V4: &str = "198.51.100.127";
    const V6: &str = "2001:db8:1::1";

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn status_of<'a>(checks: &'a [MailCheckItem], id: &str) -> (Status, &'a str) {
        let c = checks.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no {id} item"));
        (c.status, c.detail.as_str())
    }

    #[test]
    fn dig_output_is_read_per_record_type() {
        assert_eq!(parse_dig_short("198.51.100.127\n", "A"), vec![V4]);
        assert_eq!(parse_dig_short("example.com.\n198.51.100.127\n", "A"), vec![V4]);
        assert_eq!(parse_dig_short("2001:DB8:1:0::1\n", "AAAA"), vec![V6]);
        assert_eq!(
            parse_dig_short("20 backup.example.com.\n10 Mail.Example.com.\n0 .\n", "MX"),
            vec!["mail.example.com", "backup.example.com"]
        );
        assert_eq!(parse_dig_short("panel.example.com.\n", "PTR"), vec!["panel.example.com"]);
        assert_eq!(
            parse_dig_short("127.0-127.100.51.198.in-addr.arpa.\npanel.example.com.\n", "PTR"),
            vec!["panel.example.com"]
        );
        assert_eq!(
            parse_dig_short("\"v=spf1 mx -all\"\n\"google-site-verification=abc\"\n", "TXT"),
            vec!["v=spf1 mx -all", "google-site-verification=abc"]
        );
        assert!(parse_dig_short(";; communications error to 1.1.1.1#53: timed out\n", "A").is_empty());
        assert!(parse_dig_short("", "TXT").is_empty());
    }

    #[test]
    fn dig_is_never_handed_a_name_it_would_read_as_an_option() {
        for name in ["-f/etc/shadow", "+tcp", "@203.0.113.9", "-x", "mx.example.com -f/etc/shadow", "", ".", "a..b", "mx.-evil.com"] {
            for rtype in ["A", "AAAA", "MX", "TXT", "NS", "SOA", "PTR"] {
                assert_eq!(dig_args(name, rtype, "1.1.1.1"), None, "{name} {rtype}");
            }
        }
        assert_eq!(dig_args("example.com", "ANY", "1.1.1.1"), None);
        assert_eq!(
            dig_args("_dmarc.Example.com.", "TXT", "1.1.1.1").unwrap(),
            vec!["+short", "+time=2", "+tries=1", "@1.1.1.1", "-t", "TXT", "-q", "_dmarc.Example.com."]
        );
        assert_eq!(
            dig_args("2001:db8::1", "PTR", "8.8.8.8").unwrap(),
            vec!["+short", "+time=2", "+tries=1", "@8.8.8.8", "-x", "2001:db8::1"]
        );
        assert_eq!(dig_args("mail.example.com", "PTR", "8.8.8.8"), None);
    }

    #[tokio::test]
    async fn a_crafted_answer_fails_the_lookup_without_running_dig() {
        let dig = Dig::default();
        assert!(matches!(dig.lookup("-f/etc/shadow", "MX").await, Lookup::Failed(_)));
        assert!(matches!(dig.lookup("-f/etc/shadow", "PTR").await, Lookup::Failed(_)));
        assert_eq!(dig.down(), None);
    }

    #[test]
    fn an_soa_answer_keeps_the_primary_name_server_and_the_serial() {
        assert_eq!(
            parse_dig_short("NS1.Example.com. hostmaster.example.com. 2026120310 10800 3600 604800 3600\n", "SOA"),
            vec!["ns1.example.com", "2026120310"]
        );
        assert_eq!(
            parse_soa_short("ns1.example.com hostmaster.example.com 2026120310 10800 3600 604800 3600"),
            Some(("ns1.example.com".to_string(), 2026120310))
        );
        assert!(parse_dig_short(";; communications error to 1.1.1.1#53: timed out\n", "SOA").is_empty());
        assert!(parse_dig_short("example.com.\n", "SOA").is_empty());
        assert_eq!(parse_soa_short("ns1.example.com hostmaster.example.com soon 1 2 3 4"), None);
    }

    #[test]
    fn a_long_txt_record_is_put_back_together() {
        assert_eq!(
            unquote_txt("\"v=DKIM1; k=rsa; p=MIIB\" \"IjANBg\""),
            "v=DKIM1; k=rsa; p=MIIBIjANBg"
        );
        assert_eq!(unquote_txt("\"a \\\"b\\\" \\092 c\""), "a \"b\" \\ c");
    }

    #[test]
    fn spf_terms() {
        assert_eq!(
            parse_term("-all"),
            Some(Term::Mechanism { qualifier: '-', name: "all".into(), arg: None, prefix: None, prefix6: None })
        );
        assert_eq!(
            parse_term("ip6:2001:db8::/32"),
            Some(Term::Mechanism {
                qualifier: '+',
                name: "ip6".into(),
                arg: Some("2001:db8::".into()),
                prefix: Some(32),
                prefix6: None
            })
        );
        assert_eq!(
            parse_term("~a:mail.example.com/24//64"),
            Some(Term::Mechanism {
                qualifier: '~',
                name: "a".into(),
                arg: Some("mail.example.com".into()),
                prefix: Some(24),
                prefix6: Some(64)
            })
        );
        assert_eq!(parse_term("redirect=_spf.example.net"), Some(Term::Redirect("_spf.example.net".into())));
        assert_eq!(parse_term("exp=explain.example.com"), Some(Term::Modifier));
        assert_eq!(parse_term("ip4:198.51.100.0/x"), None);
    }

    #[test]
    fn cidr_matching() {
        assert!(in_cidr(ip("198.51.100.127"), ip("198.51.100.0"), 24));
        assert!(!in_cidr(ip("198.51.101.1"), ip("198.51.100.0"), 24));
        assert!(in_cidr(ip("198.51.100.127"), ip("0.0.0.0"), 0));
        assert!(in_cidr(ip("2001:db8:1::1"), ip("2001:db8::"), 32));
        assert!(!in_cidr(ip("2001:db9::1"), ip("2001:db8::"), 32));
        assert!(!in_cidr(ip("198.51.100.127"), ip("2001:db8::"), 0));
    }

    #[tokio::test]
    async fn the_panels_spf_record_covers_what_it_names_and_nothing_else() {
        let dns = Table::default()
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 -all"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "A", &[V4]);
        assert_eq!(spf_check(&dns, "example.com", ip(V4)).await.result, Spf::Pass);
        let v6 = spf_check(&dns, "Example.com", ip(V6)).await;
        assert_eq!(v6.result, Spf::Fail);
        assert_eq!(v6.record.as_deref(), Some("v=spf1 mx ip4:198.51.100.127 -all"));

        let dns = Table::default()
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all"])
            .with("example.com", "MX", &["mail.example.com"]);
        assert_eq!(spf_check(&dns, "example.com", ip(V6)).await.result, Spf::Pass);
        assert_eq!(spf_check(&dns, "example.com", ip("2001:db8:1::2")).await.result, Spf::Fail);

        let dns = Table::default()
            .with("example.com", "TXT", &["v=spf1 mx -all"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "AAAA", &[V6]);
        assert_eq!(spf_check(&dns, "example.com", ip(V6)).await.result, Spf::Pass);
    }

    #[tokio::test]
    async fn spf_includes_redirects_and_broken_records() {
        let dns = Table::default()
            .with("a.example", "TXT", &["v=spf1 include:_spf.b.example ~all"])
            .with("_spf.b.example", "TXT", &["v=spf1 ip4:198.51.100.0/24 -all"])
            .with("r.example", "TXT", &["v=spf1 redirect=_spf.b.example"])
            .with("two.example", "TXT", &["v=spf1 -all", "v=spf1 mx -all"])
            .with("none.example", "TXT", &["some-verification=1"])
            .with("bad.example", "TXT", &["v=spf1 include:missing.example -all"])
            .with("typo.example", "TXT", &["v=spf1 ipv4:198.51.100.127 -all"])
            .with("neutral.example", "TXT", &["v=spf1 ?all"]);
        assert_eq!(spf_check(&dns, "a.example", ip(V4)).await.result, Spf::Pass);
        assert_eq!(spf_check(&dns, "a.example", ip("203.0.113.9")).await.result, Spf::SoftFail);
        assert_eq!(spf_check(&dns, "r.example", ip(V4)).await.result, Spf::Pass);
        assert_eq!(spf_check(&dns, "r.example", ip(V6)).await.result, Spf::Fail);
        assert_eq!(spf_check(&dns, "two.example", ip(V4)).await.result, Spf::Multiple);
        assert_eq!(spf_check(&dns, "none.example", ip(V4)).await.result, Spf::NoRecord);
        assert_eq!(spf_check(&dns, "nowhere.example", ip(V4)).await.result, Spf::NoRecord);
        assert!(matches!(spf_check(&dns, "bad.example", ip(V4)).await.result, Spf::Broken(_)));
        assert!(matches!(spf_check(&dns, "typo.example", ip(V4)).await.result, Spf::Broken(_)));
        assert_eq!(spf_check(&dns, "neutral.example", ip(V4)).await.result, Spf::Neutral);
    }

    #[tokio::test]
    async fn spf_stops_at_ten_lookups_and_reports_failed_ones() {
        let mut dns = Table::default();
        for i in 0..12 {
            dns = dns.with(&format!("l{i}.example"), "TXT", &[&format!("v=spf1 include:l{}.example -all", i + 1)]);
        }
        assert!(matches!(spf_check(&dns, "l0.example", ip(V4)).await.result, Spf::Broken(_)));

        let dns = Table::default()
            .with("example.com", "TXT", &["v=spf1 mx -all"])
            .failing("example.com", "MX");
        assert!(matches!(spf_check(&dns, "example.com", ip(V4)).await.result, Spf::Unknown(_)));
        let dns = Table::default().failing("example.com", "TXT");
        assert!(matches!(spf_check(&dns, "example.com", ip(V4)).await.result, Spf::Unknown(_)));
    }

    fn v4_addrs(
        named: &str,
        interfaces: &[(&str, &str)],
        ipv4: Option<&str>,
        source4: Ipv4Source,
        bind4: Bind4,
    ) -> MailAddrs {
        let facts4 = Ipv4Facts {
            host: "panel.example.com".into(),
            named: vec![named.to_string()],
            interfaces: interfaces
                .iter()
                .map(|(dev, ip)| (dev.to_string(), ip.to_string()))
                .collect(),
            default_source: interfaces.first().map(|(_, ip)| ip.to_string()),
        };
        MailAddrs {
            helo: "panel.example.com".into(),
            ipv4: ipv4.map(str::to_string),
            ipv6: None,
            facts: Ipv6Facts::default(),
            has_ipv4: !facts4.interfaces.is_empty(),
            facts4,
            ipv6_missing: None,
            source4,
            bind4,
            relayhost: String::new(),
            sends_ipv6: false,
            held: Vec::new(),
            ipv6_off: Vec::new(),
        }
    }

    const V4B: &str = "203.0.113.9";

    #[test]
    fn the_ipv4_address_item_says_whose_address_dns_has() {
        let it = ipv4_address_item(&v4_addrs(V4, &[("eth0", V4)], Some(V4), Ipv4Source::AsPublished, Bind4::Unset));
        assert_eq!(it.status, Status::Ok);
        assert!(it.detail.contains("is on this server"), "{}", it.detail);
        let it = ipv4_address_item(&v4_addrs(V4, &[("ens5", "10.0.0.5")], Some(V4), Ipv4Source::AsPublished, Bind4::Unset));
        assert_eq!(it.status, Status::Ok);
        assert!(it.detail.contains("behind NAT"), "{}", it.detail);
        let it = ipv4_address_item(&v4_addrs("104.16.1.1", &[("eth0", V4)], Some(V4), Ipv4Source::AsPublished, Bind4::Unset));
        assert_eq!(it.status, Status::Warn);
        assert!(it.detail.starts_with(&format!("{V4} is on this server")), "{}", it.detail);
        assert!(it.detail.contains("panel.example.com resolves to 104.16.1.1, which is not an address of this server"), "{}", it.detail);
        assert!(it.detail.contains("run Reconcile on each domain"), "{}", it.detail);
        let it = ipv4_address_item(&v4_addrs(V4, &[], None, Ipv4Source::AsPublished, Bind4::Unset));
        assert_eq!(it.status, Status::Fail);
    }

    #[test]
    fn the_ipv4_address_item_says_whether_postfix_is_pinned() {
        let two: &[(&str, &str)] = &[("eth0", V4), ("eth0", V4B)];
        let pin = || Ipv4Source::Pin { default: V4.into() };
        let item_for = |source4, bind4| ipv4_address_item(&v4_addrs(V4B, two, Some(V4B), source4, bind4));

        let it = item_for(pin(), Bind4::Ours(Some(V4B.into())));
        assert_eq!(it.status, Status::Ok);
        assert!(it.detail.contains(&format!("would send from {V4}, so Postfix is set to send from {V4B}")), "{}", it.detail);
        let it = item_for(pin(), Bind4::ByHand(V4B.into()));
        assert_eq!(it.status, Status::Ok);
        assert!(it.detail.contains("set by hand"), "{}", it.detail);
        for bind4 in [Bind4::Unset, Bind4::Ours(None), Bind4::Ours(Some(V4.into()))] {
            let it = item_for(pin(), bind4);
            assert_eq!(it.status, Status::Fail);
            assert!(it.detail.contains(&format!("sends from {V4} unless told otherwise")), "{}", it.detail);
            assert!(it.detail.contains("Save the outgoing mail setting"), "{}", it.detail);
        }
        let it = item_for(Ipv4Source::AsPublished, Bind4::Ours(Some("192.0.2.7".into())));
        assert_eq!(it.status, Status::Fail);
        assert!(it.detail.contains("still set to send from 192.0.2.7, which is no longer an address of this server"), "{}", it.detail);
        assert!(it.detail.contains("Save the outgoing mail setting"), "{}", it.detail);
        let cannot = Ipv4Source::CannotPin {
            default: V4.into(),
            why: "connections from 203.0.113.9 would leave through eth0, not through eth1, the interface the address is on".into(),
        };
        let it = item_for(cannot, Bind4::Unset);
        assert_eq!(it.status, Status::Fail);
        assert!(it.detail.contains(&format!("Postfix could not be set to send from {V4B}: connections from")), "{}", it.detail);
        assert!(it.detail.contains(&format!("Point the panel hostname at {V4}")), "{}", it.detail);
        let it = item_for(pin(), Bind4::ByHand(V4.into()));
        assert_eq!(it.status, Status::Fail);
        assert!(it.detail.contains(&format!("set by hand to send from {V4}")), "{}", it.detail);
        assert!(it.detail.contains("postconf -X smtp_bind_address"), "{}", it.detail);
        let it = item_for(Ipv4Source::AsPublished, Bind4::ByHand("10.0.0.5".into()));
        assert_eq!(it.status, Status::Ok);
        assert_eq!(item_for(Ipv4Source::Unknown, Bind4::Unset).status, Status::Ok);
        let mut relayed = v4_addrs(V4B, two, Some(V4B), pin(), Bind4::ByHand(V4.into()));
        relayed.relayhost = "[smtp.example.net]:587".into();
        assert_eq!(ipv4_address_item(&relayed).status, Status::Ok);
    }

    fn healthy_dns() -> Table {
        Table::default()
            .with(V6, "PTR", &["panel.example.com"])
            .with("panel.example.com", "AAAA", &[V6])
            .with(V4, "PTR", &["panel.example.com"])
            .with("panel.example.com", "A", &[V4])
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "A", &[V4])
            .with("mail.example.com", "AAAA", &[V6])
    }

    fn address_ok() -> MailCheckItem {
        item("address", "Public IPv6 address", Status::Ok, "on this server")
    }

    #[tokio::test]
    async fn a_family_is_ready_when_every_check_passes() {
        let dns = healthy_dns();
        let domains = Ok(vec!["example.com".to_string()]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert!(check.ready, "{:?}", check.checks);
        let ids: Vec<&str> = check.checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["address", "ptr", "fcrdns", "helo", "spf"]);
        assert!(check.checks.iter().all(|c| c.status == Status::Ok));
        let check = family_check(&dns, Family::V4, Some(V4.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert!(check.ready);
    }

    #[tokio::test]
    async fn no_ptr_means_not_ready_and_the_message_says_what_to_do() {
        let dns = Table::default()
            .with("panel.example.com", "AAAA", &[V6])
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all"]);
        let domains = Ok(vec!["example.com".to_string()]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert!(!check.ready);
        let (status, detail) = status_of(&check.checks, "ptr");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("550 5.7.25") && detail.contains("hosting provider"), "{detail}");
        assert_eq!(status_of(&check.checks, "fcrdns").0, Status::Fail);
        assert_eq!(status_of(&check.checks, "helo").0, Status::Ok);
        let msg = not_ready_message(&check);
        assert!(msg.starts_with("IPv6 is not ready to send mail from."), "{msg}");
        assert!(msg.contains("no reverse DNS record") && msg.contains("1 more"), "{msg}");
    }

    #[tokio::test]
    async fn a_ptr_that_does_not_resolve_back_fails_and_a_generic_one_warns() {
        let dns = healthy_dns()
            .with(V6, "PTR", &["static.1.0.0.0.clients.example.net"])
            .with("static.1.0.0.0.clients.example.net", "AAAA", &["2001:db8:ffff::1"]);
        let domains = Ok(vec!["example.com".to_string()]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert_eq!(status_of(&check.checks, "ptr").0, Status::Warn);
        assert_eq!(status_of(&check.checks, "fcrdns").0, Status::Fail);
        assert!(!check.ready);

        let dns = healthy_dns()
            .with(V6, "PTR", &["static.1.0.0.0.clients.example.net"])
            .with("static.1.0.0.0.clients.example.net", "AAAA", &[V6]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert_eq!(status_of(&check.checks, "ptr").0, Status::Warn);
        assert_eq!(status_of(&check.checks, "fcrdns").0, Status::Ok);
        assert!(check.ready);
    }

    #[tokio::test]
    async fn one_domain_whose_spf_leaves_the_address_out_blocks_the_family() {
        let dns = healthy_dns()
            .with("old.example", "TXT", &["v=spf1 mx ip4:198.51.100.127 -all"])
            .with("unset.example", "TXT", &["some-verification=1"]);
        let domains = Ok(vec!["example.com".to_string(), "old.example".to_string(), "unset.example".to_string()]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        let (status, detail) = status_of(&check.checks, "spf");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("old.example") && !detail.contains("unset.example"), "{detail}");
        assert!(!check.ready);
        let domains = Ok(vec!["example.com".to_string(), "unset.example".to_string()]);
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert_eq!(status_of(&check.checks, "spf").0, Status::Warn);
        assert!(check.ready);
    }

    #[tokio::test]
    async fn without_an_address_or_without_dns_nothing_is_ready() {
        let missing = item("address", "Public IPv6 address", Status::Fail, "no address");
        let domains = Ok(Vec::new());
        let check = family_check(&healthy_dns(), Family::V6, None, missing, "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert!(!check.ready);
        assert_eq!(check.checks.len(), 1);

        let dns = Table::default()
            .failing(V6, "PTR")
            .failing("panel.example.com", "AAAA");
        let check = family_check(&dns, Family::V6, Some(V6.into()), address_ok(), "panel.example.com", &domains, &FamilyCtx::default()).await;
        assert!(!check.ready);
        let (status, detail) = status_of(&check.checks, "ptr");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("could not be looked up: no resolver"), "{detail}");
        assert_eq!(status_of(&check.checks, "helo").0, Status::Fail);
    }

    const KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA";

    fn ctx<'a>(zone_ns: Option<&'a [String]>, ipv6: Option<&'a str>, own: &'a [String]) -> DomainCtx<'a> {
        DomainCtx {
            domain: "example.com",
            own_ipv4s: &[],
            zones: &[],
            relay: None,
            ipv4_only: false,
            ipv4: Some(V4),
            ipv6,
            own_ipv6s: own,
            zone_ns,
            parent_zone: None,
            dkim_key: Some(KEY),
            foreign_v4: None,
            ipv6_route: None,
            ipv6_off: false,
        }
    }

    fn domain_dns() -> Table {
        healthy_dns()
            .with("example.com", "NS", &["ns1.example.com", "ns2.example.com"])
            .with("default._domainkey.example.com", "TXT", &[&format!("v=DKIM1; k=rsa; p={KEY}")])
            .with("_dmarc.example.com", "TXT", &["v=DMARC1; p=none; rua=mailto:postmaster@example.com"])
    }

    #[tokio::test]
    async fn a_domain_with_all_records_for_both_protocols_passes() {
        let ns = vec!["ns1.example.com".to_string(), "ns2.example.com".to_string()];
        let own = vec![V6.to_string()];
        let (managed, checks) = domain_checks(&domain_dns(), &ctx(Some(&ns), Some(V6), &own)).await;
        assert!(managed);
        let ids: Vec<&str> = checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["mx", "a", "aaaa", "spf", "dkim", "dmarc"]);
        assert!(checks.iter().all(|c| c.status == Status::Ok), "{checks:?}");
    }

    #[tokio::test]
    async fn a_zone_from_before_ipv6_is_told_to_reconcile() {
        let dns = Table::default()
            .with("example.com", "NS", &["ns1.example.com", "ns2.example.com"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "A", &[V4])
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 -all"])
            .with("default._domainkey.example.com", "TXT", &[&format!("v=DKIM1; k=rsa; p={KEY}")])
            .with("_dmarc.example.com", "TXT", &["v=DMARC1; p=none"]);
        let ns = vec!["ns1.example.com".to_string(), "ns2.example.com".to_string()];
        let own = vec![V6.to_string()];
        let (managed, checks) = domain_checks(&dns, &ctx(Some(&ns), Some(V6), &own)).await;
        assert!(managed);
        let (status, detail) = status_of(&checks, "spf");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("does not allow mail from 2001:db8:1::1"), "{detail}");
        assert!(detail.contains("Run Reconcile on example.com"), "{detail}");
        assert!(detail.contains("\"v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all\""), "{detail}");
        let (status, detail) = status_of(&checks, "aaaa");
        assert_eq!(status, Status::Warn);
        assert!(detail.contains("mail.example.com AAAA 2001:db8:1::1"), "{detail}");
        assert_eq!(status_of(&checks, "a").0, Status::Ok);

        let (_, checks) = domain_checks(&dns, &ctx(Some(&ns), None, &[])).await;
        assert!(checks.iter().all(|c| c.status == Status::Ok), "{checks:?}");
    }

    #[tokio::test]
    async fn a_domain_hosted_elsewhere_gets_the_exact_records_to_add() {
        let dns = Table::default().with("example.com", "NS", &["dns1.registrar.example"]);
        let own = vec![V6.to_string()];
        let (managed, checks) = domain_checks(&dns, &ctx(None, Some(V6), &own)).await;
        assert!(!managed);
        let (status, detail) = status_of(&checks, "mx");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("where the DNS of example.com is hosted: example.com MX 10 mail.example.com"), "{detail}");
        assert!(status_of(&checks, "a").1.contains("mail.example.com A 198.51.100.127"));
        assert!(status_of(&checks, "spf").1.contains("example.com TXT \"v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all\""));
        let (status, detail) = status_of(&checks, "dkim");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains(&format!("default._domainkey.example.com TXT \"v=DKIM1; k=rsa; p={KEY}\"")), "{detail}");
        assert_eq!(status_of(&checks, "dmarc").0, Status::Warn);

        let ns = vec!["ns1.example.com".to_string(), "ns2.example.com".to_string()];
        let (managed, checks) = domain_checks(&dns, &ctx(Some(&ns), Some(V6), &own)).await;
        assert!(!managed);
        assert_eq!(status_of(&checks, "ns").0, Status::Warn);
        assert!(status_of(&checks, "mx").1.contains("where the DNS of example.com is hosted"));
    }

    #[tokio::test]
    async fn wrong_records_are_failures() {
        let ns = vec!["ns1.example.com".to_string()];
        let own = vec![V6.to_string()];
        let dns = domain_dns()
            .with("mail.example.com", "A", &["203.0.113.50"])
            .with("mail.example.com", "AAAA", &["2001:db8:ffff::1"])
            .with("example.com", "TXT", &["v=spf1 -all", "v=spf1 mx -all"])
            .with("default._domainkey.example.com", "TXT", &["v=DKIM1; k=rsa; p=SomeOtherKey"])
            .with("_dmarc.example.com", "TXT", &["v=DMARC1; p=none", "v=DMARC1; p=reject"]);
        let (_, checks) = domain_checks(&dns, &ctx(Some(&ns), Some(V6), &own)).await;
        for id in ["a", "aaaa", "spf", "dkim", "dmarc"] {
            assert_eq!(status_of(&checks, id).0, Status::Fail, "{id}");
        }
        assert!(status_of(&checks, "spf").1.contains("more than one SPF record"));
        let detail = status_of(&checks, "aaaa").1;
        assert!(
            detail.contains("Remove it under Domains > example.com > DNS records, then run Reconcile on example.com: with IPv6 on it adds mail.example.com AAAA 2001:db8:1::1."),
            "{detail}"
        );

        let (_, checks) = domain_checks(&dns, &ctx(Some(&ns), None, &[])).await;
        let (status, detail) = status_of(&checks, "aaaa");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("Remove it under Domains > example.com > DNS records"), "{detail}");
    }

    #[tokio::test]
    async fn a_mail_host_on_any_address_of_this_server_is_this_server() {
        let ns = vec!["ns1.example.com".to_string()];
        let dns = domain_dns().with("mail.example.com", "A", &["198.51.100.200"]);
        let own = vec!["198.51.100.200".to_string()];
        let mut c = ctx(Some(&ns), None, &[]);
        assert_eq!(status_of(&domain_checks(&dns, &c).await.1, "a").0, Status::Fail);
        c.own_ipv4s = &own;
        assert_eq!(status_of(&domain_checks(&dns, &c).await.1, "a").0, Status::Ok);
    }

    #[tokio::test]
    async fn mail_received_by_an_outside_host_gets_no_advice_about_that_hosts_records() {
        let ns = vec!["ns1.example.com".to_string()];
        let own = vec![V6.to_string()];
        let dns = domain_dns()
            .with("example.com", "MX", &["mx.filter.example"])
            .with("mx.filter.example", "A", &["203.0.113.50"])
            .with("mx.filter.example", "AAAA", &["2001:db8:ffff::1"]);
        let mut c = ctx(Some(&ns), Some(V6), &own);
        let (_, checks) = domain_checks(&dns, &c).await;
        let (status, detail) = status_of(&checks, "a");
        assert_eq!(status, Status::Warn);
        assert!(detail.contains("received by mx.filter.example") && !detail.contains("Reconcile"), "{detail}");
        assert!(!checks.iter().any(|c| c.id == "aaaa"), "{checks:?}");

        let zones = vec!["filter.example".to_string()];
        c.zones = &zones;
        let (_, checks) = domain_checks(&dns, &c).await;
        let (status, detail) = status_of(&checks, "a");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("in the zone filter.example"), "{detail}");
    }

    #[tokio::test]
    async fn with_a_relay_its_address_is_what_the_records_must_allow() {
        let domains = Ok(vec!["example.com".to_string()]);
        let relay = Some("[smtp.example.net]:587");
        let family = FamilyCtx { relay, ..FamilyCtx::default() };
        let check = family_check(&Table::default(), Family::V4, Some(V4.into()), address_ok(), "panel.example.com", &domains, &family).await;
        assert!(check.ready, "{:?}", check.checks);
        let ids: Vec<&str> = check.checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["address", "relay"]);

        let ns = vec!["ns1.example.com".to_string()];
        let mut c = ctx(Some(&ns), None, &[]);
        c.relay = relay;
        let own_ip = vec![V6.to_string()];
        c.own_ipv6s = &own_ip;
        let (_, checks) = domain_checks(&domain_dns(), &c).await;
        let (status, detail) = status_of(&checks, "spf");
        assert_eq!(status, Status::Warn);
        assert!(detail.contains("names only this server"), "{detail}");
        let dns = domain_dns()
            .with("example.com", "TXT", &["v=spf1 include:spf.example.net -all"])
            .with("spf.example.net", "TXT", &["v=spf1 ip4:203.0.113.9 -all"]);
        assert_eq!(status_of(&domain_checks(&dns, &c).await.1, "spf").0, Status::Ok);
    }

    #[tokio::test]
    async fn an_aaaa_for_this_server_is_a_warning_while_postfix_takes_ipv4_only() {
        let ns = vec!["ns1.example.com".to_string()];
        let own = vec![V6.to_string()];
        let mut c = ctx(Some(&ns), None, &own);
        assert_eq!(status_of(&domain_checks(&domain_dns(), &c).await.1, "aaaa").0, Status::Ok);
        c.ipv4_only = true;
        assert_eq!(status_of(&domain_checks(&domain_dns(), &c).await.1, "aaaa").0, Status::Warn);
        assert!(ipv4_only("ipv4\n"));
        for both in ["all", "ipv4, ipv6", "ipv6", ""] {
            assert!(!ipv4_only(both), "{both}");
        }
    }

    #[tokio::test]
    async fn records_with_the_panel_hostnames_foreign_address_are_called_that() {
        let ns = vec!["ns1.example.com".to_string()];
        let dns = domain_dns()
            .with("mail.example.com", "A", &["104.16.1.1"])
            .with("example.com", "TXT", &["v=spf1 mx ip4:104.16.1.1 -all"]);
        let mut c = ctx(Some(&ns), None, &[]);
        c.foreign_v4 = Some("104.16.1.1");
        let (_, checks) = domain_checks(&dns, &c).await;
        let (status, detail) = status_of(&checks, "a");
        assert_eq!(status, Status::Fail);
        assert!(
            detail.contains("resolves to 104.16.1.1, the address the panel hostname has, and that is not this server (198.51.100.127)"),
            "{detail}"
        );
        assert!(detail.contains("Run Reconcile on example.com"), "{detail}");
        let (status, detail) = status_of(&checks, "spf");
        assert_eq!(status, Status::Fail);
        assert!(detail.contains("does not allow mail from 198.51.100.127"), "{detail}");
        assert!(detail.contains("It names 104.16.1.1, the address the panel hostname has"), "{detail}");
        let dns = domain_dns().with("mail.example.com", "A", &["203.0.113.50"]);
        let (_, checks) = domain_checks(&dns, &c).await;
        assert!(status_of(&checks, "a").1.contains("resolves to 203.0.113.50, not to this server"));
    }

    #[tokio::test]
    async fn the_domain_check_says_when_a_domain_is_held_to_ipv4_and_what_to_fix() {
        let ns = vec!["ns1.example.com".to_string(), "ns2.example.com".to_string()];
        let own = vec![V6.to_string()];
        let lacks = Table::default()
            .with("example.com", "NS", &["ns1.example.com", "ns2.example.com"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "A", &[V4])
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 -all"])
            .with("default._domainkey.example.com", "TXT", &[&format!("v=DKIM1; k=rsa; p={KEY}")])
            .with("_dmarc.example.com", "TXT", &["v=DMARC1; p=none"]);
        let route_item = |checks: &[MailCheckItem]| checks.iter().find(|c| c.id == "ipv6").cloned();

        let mut c = ctx(Some(&ns), Some(V6), &own);
        c.ipv6_route = Some(Ipv6Route::Held);
        let (_, checks) = domain_checks(&lacks, &c).await;
        let ids: Vec<&str> = checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["mx", "a", "aaaa", "spf", "ipv6", "dkim", "dmarc"]);
        assert_eq!(status_of(&checks, "spf").0, Status::Fail);
        let held = route_item(&checks).unwrap();
        assert_eq!(held.status, Status::Warn);
        assert_eq!(held.label, "Outgoing mail over IPv6");
        assert!(
            held.detail.starts_with(&format!(
                "Mail from example.com goes out over IPv4 only, because its SPF record does not allow mail from {V6}."
            )),
            "{}",
            held.detail
        );
        assert!(held.detail.contains("then save the outgoing mail setting again (Settings > Mail)"), "{}", held.detail);

        c.ipv6_route = Some(Ipv6Route::Free);
        let (_, checks) = domain_checks(&lacks, &c).await;
        let free = route_item(&checks).unwrap();
        assert!(free.detail.contains("Postfix does not keep its mail on IPv4 yet"), "{}", free.detail);
        c.ipv6_route = Some(Ipv6Route::Forced);
        let (_, checks) = domain_checks(&lacks, &c).await;
        let forced = route_item(&checks).unwrap();
        assert!(forced.detail.contains("\"Use IPv6 anyway\""), "{}", forced.detail);

        c.ipv6_route = Some(Ipv6Route::Held);
        let (_, checks) = domain_checks(&domain_dns(), &c).await;
        assert_eq!(status_of(&checks, "spf").0, Status::Ok);
        let lifted = route_item(&checks).unwrap();
        assert!(lifted.detail.contains("Nothing stands in the way now"), "{}", lifted.detail);
        let down = domain_dns().failing("example.com", "TXT");
        let (_, checks) = domain_checks(&down, &c).await;
        assert!(route_item(&checks).unwrap().detail.contains("could not be looked up just now"));

        for route in [Some(Ipv6Route::Free), Some(Ipv6Route::Forced), None] {
            c.ipv6_route = route;
            let (_, checks) = domain_checks(&domain_dns(), &c).await;
            assert!(route_item(&checks).is_none(), "{route:?}");
        }
        let mut no_v6 = ctx(Some(&ns), None, &[]);
        no_v6.ipv6_route = Some(Ipv6Route::Held);
        let (_, checks) = domain_checks(&lacks, &no_v6).await;
        assert!(route_item(&checks).is_none());
    }

    #[test]
    fn domains_held_to_ipv4_do_not_keep_ipv6_from_being_ready() {
        let domains = vec!["example.com".to_string(), "old.example".to_string(), "new.example".to_string()];
        let results = vec![
            ("example.com".to_string(), Spf::Pass),
            ("old.example".to_string(), Spf::Fail),
            ("new.example".to_string(), Spf::SoftFail),
        ];
        let held = vec!["new.example".to_string(), "old.example".to_string()];
        let it = spf_sweep_item(&domains, &results, V6, &held, &[], &[]);
        assert_eq!(it.status, Status::Warn);
        assert!(it.detail.contains("old.example, new.example"), "{}", it.detail);
        assert!(it.detail.contains("Postfix sends mail from those domains over IPv4 only"), "{}", it.detail);
        let it = spf_sweep_item(&domains, &results, V6, &held[1..], &[], &[]);
        assert_eq!(it.status, Status::Fail);
        assert_eq!(spf_sweep_item(&domains, &results, V6, &[], &[], &[]).status, Status::Fail);
    }

    #[tokio::test]
    async fn a_domain_with_ipv6_off_is_checked_for_ipv4_and_told_where_the_switch_is() {
        let ns = vec!["ns1.example.com".to_string(), "ns2.example.com".to_string()];
        let own = vec![V6.to_string()];
        let dns = Table::default()
            .with("example.com", "NS", &["ns1.example.com", "ns2.example.com"])
            .with("example.com", "MX", &["mail.example.com"])
            .with("mail.example.com", "A", &[V4])
            .with("example.com", "TXT", &["v=spf1 mx ip4:198.51.100.127 -all"])
            .with("default._domainkey.example.com", "TXT", &[&format!("v=DKIM1; k=rsa; p={KEY}")])
            .with("_dmarc.example.com", "TXT", &["v=DMARC1; p=none"]);
        let mut c = ctx(Some(&ns), Some(V6), &own);
        c.ipv6_off = true;
        let (_, checks) = domain_checks(&dns, &c).await;
        assert!(checks.iter().all(|i| i.status == Status::Ok), "{checks:?}");
        assert!(status_of(&checks, "aaaa").1.contains("IPv6 is off for example.com (Domains > example.com > IPv6)"));
        assert!(!status_of(&checks, "spf").1.contains("Reconcile"));
        c.ipv6_route = Some(Ipv6Route::Held);
        let (_, checks) = domain_checks(&dns, &c).await;
        let (status, detail) = status_of(&checks, "ipv6");
        assert_eq!(status, Status::Warn);
        assert!(detail.contains("IPv6 is off for example.com (Domains > example.com > IPv6)"), "{detail}");
        assert!(detail.contains("Switch IPv6 on for example.com"), "{detail}");
        c.ipv6_off = false;
        let (_, checks) = domain_checks(&dns, &c).await;
        assert!(status_of(&checks, "spf").1.contains("Run Reconcile on example.com"));
    }

    #[test]
    fn a_helo_name_in_a_zone_here_is_published_by_the_switch() {
        let zone_off = ("example.com".to_string(), false);
        let zone_on = ("example.com".to_string(), true);
        let it = helo_item(&Lookup::Empty, "panel.example.com", V6, Family::V6, Some(&zone_off));
        assert_eq!(it.status, Status::Fail);
        assert!(it.detail.contains("has no AAAA record"), "{}", it.detail);
        assert!(it.detail.contains("switch IPv6 on for it (Domains > example.com > IPv6) to publish panel.example.com AAAA 2001:db8:1::1"), "{}", it.detail);
        let it = helo_item(&Lookup::Records(vec!["2001:db8:ffff::1".into()]), "panel.example.com", V6, Family::V6, Some(&zone_on));
        assert!(it.detail.contains("resolves to 2001:db8:ffff::1, not 2001:db8:1::1"), "{}", it.detail);
        assert!(it.detail.contains("run Reconcile on example.com"), "{}", it.detail);
        assert_eq!(helo_item(&Lookup::Records(vec![V6.into()]), "panel.example.com", V6, Family::V6, Some(&zone_off)).status, Status::Ok);
        assert!(helo_item(&Lookup::Empty, "panel.example.com", V6, Family::V6, None).detail.contains("Add the record panel.example.com AAAA"));
        assert!(helo_item(&Lookup::Empty, "panel.example.com", V4, Family::V4, Some(&zone_off)).detail.contains("Add the record panel.example.com A"));
        let forward = vec![("panel.example.com".to_string(), Lookup::Empty)];
        let it = fcrdns_item(&forward, V6, "panel.example.com", Family::V6, Some(&zone_off));
        assert!(it.detail.contains("at your hosting provider. Its zone example.com is on this panel"), "{}", it.detail);
        let it = fcrdns_item(&forward, V6, "panel.example.com", Family::V6, None);
        assert!(it.detail.ends_with("at your hosting provider, or add the record panel.example.com AAAA 2001:db8:1::1."), "{}", it.detail);
    }

    #[test]
    fn the_ipv6_address_item_says_the_address_was_chosen() {
        let mut a = v4_addrs(V4, &[("eth0", V4)], Some(V4), Ipv4Source::AsPublished, Bind4::Unset);
        a.ipv6 = Some(V6.into());
        a.facts = Ipv6Facts { host: "panel.example.com".into(), published: None, on_interfaces: vec![V6.into()], setting: V6.into() };
        let it = ipv6_address_item(&a);
        assert_eq!(it.status, Status::Ok);
        assert!(it.detail.contains("chosen under Settings > DNS & SSL > IPv6"), "{}", it.detail);
        a.facts.setting.clear();
        assert_eq!(ipv6_address_item(&a).status, Status::Warn);
    }

    #[test]
    fn domains_with_ipv6_off_do_not_keep_ipv6_from_being_ready() {
        let domains = vec!["example.com".to_string(), "off.example".to_string(), "old.example".to_string()];
        let results = vec![
            ("example.com".to_string(), Spf::Pass),
            ("off.example".to_string(), Spf::Fail),
            ("old.example".to_string(), Spf::Fail),
        ];
        let it = spf_sweep_item(&domains, &results, V6, &["old.example".to_string()], &["off.example".to_string()], &[]);
        assert_eq!(it.status, Status::Warn);
        assert!(it.detail.contains("The SPF record of old.example does not allow mail from 2001:db8:1::1"), "{}", it.detail);
        assert!(it.detail.contains("IPv6 is off for off.example under Domains, so its SPF record does not allow"), "{}", it.detail);
        assert_eq!(spf_sweep_item(&domains, &results, V6, &[], &["off.example".to_string()], &[]).status, Status::Fail);
    }

    #[test]
    fn a_domain_set_to_ipv6_anyway_does_not_keep_ipv6_from_being_ready() {
        let domains = vec!["example.com".to_string(), "forced.example".to_string(), "old.example".to_string()];
        let results = vec![
            ("example.com".to_string(), Spf::Pass),
            ("forced.example".to_string(), Spf::Fail),
            ("old.example".to_string(), Spf::SoftFail),
        ];
        let forced = vec!["forced.example".to_string()];
        let held = vec!["old.example".to_string()];
        let it = spf_sweep_item(&domains, &results, V6, &held, &[], &forced);
        assert_eq!(it.status, Status::Warn);
        assert!(
            it.detail.contains("The SPF record of forced.example does not allow mail from 2001:db8:1::1, but that domain is set to IPv6 with \"Use IPv6 anyway\""),
            "{}",
            it.detail
        );
        assert!(it.detail.contains("The SPF record of old.example does not allow mail from 2001:db8:1::1. Until it does"), "{}", it.detail);
        let it = spf_sweep_item(&domains, &results, V6, &held, &forced, &forced);
        assert_eq!(it.status, Status::Warn);
        assert!(it.detail.contains("set to IPv6 with \"Use IPv6 anyway\""), "{}", it.detail);
        assert!(!it.detail.contains("IPv6 is off for forced.example"), "{}", it.detail);
        assert_eq!(spf_sweep_item(&domains, &results, V6, &held, &[], &[]).status, Status::Fail);
        assert_eq!(spf_sweep_item(&domains, &results, V6, &[], &[], &forced).status, Status::Fail);
    }

    #[test]
    fn only_a_zone_switched_off_takes_the_helo_name_off_ipv6() {
        let z = |enabled, stored| ZoneIpv6 { enabled, stored, own_aaaa: false };
        let mut zones = BTreeMap::new();
        zones.insert("example.com".to_string(), z(false, None));
        assert_eq!(switched_off_zone(&zones, "panel.example.com"), None);
        zones.insert("example.com".to_string(), z(false, Some(false)));
        assert_eq!(switched_off_zone(&zones, "Panel.Example.com.").as_deref(), Some("example.com"));
        zones.insert("mail.example.com".to_string(), z(true, Some(true)));
        assert_eq!(zone_of(&zones, "panel.mail.example.com").map(|(name, _)| name).as_deref(), Some("mail.example.com"));
        assert_eq!(switched_off_zone(&zones, "panel.mail.example.com"), None);
        assert_eq!(switched_off_zone(&zones, "mail.example.com"), None);
        assert_eq!(switched_off_zone(&zones, "panel.example.org"), None);
    }

    #[test]
    fn the_dkim_key_is_compared_without_whitespace() {
        assert_eq!(dkim_public_key("v=DKIM1; k=rsa; p=AB CD\tEF").as_deref(), Some("ABCDEF"));
        assert_eq!(dkim_public_key("k=rsa;P=abc").as_deref(), Some("abc"));
        assert_eq!(dkim_public_key("v=spf1 mx -all"), None);
    }
}
