use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::ipc::OkResponse;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Serialize)]
pub struct FirewallStatus {
    pub ufw_enabled: bool,
    pub rules: Vec<String>,
    pub listening_ports: Vec<ListeningPort>,
    pub fail2ban_active: bool,
    pub warnings: Vec<OpenDatabase>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct OpenDatabase {
    pub port: u16,
    pub service: &'static str,
    pub rule: String,
    pub reachable: bool,
    pub message: String,
}

#[derive(Serialize)]
pub struct ListeningPort {
    pub proto: String,
    pub address: String,
    pub port: u16,
    pub process: String,
}

#[derive(Deserialize)]
pub struct PortReq {
    pub port: u16,
    #[serde(default = "default_proto")]
    pub proto: String,
    #[serde(default)]
    pub force: bool,
}

fn default_proto() -> String {
    "tcp".into()
}

#[derive(Deserialize)]
pub struct UnbanReq {
    pub jail: String,
    pub ip: String,
}

#[derive(Deserialize)]
pub struct UnbanAllReq {
    pub jail: String,
}

#[derive(Serialize)]
pub struct JailRow {
    pub name: String,
    pub banned: Vec<String>,
    pub total_failed: i64,
}

#[derive(Serialize)]
pub struct FailedByIp {
    pub ip: String,
    pub attempts: u32,
    pub last_seen: String,
}

pub async fn status() -> AgentResult<Json<FirewallStatus>> {
    let ufw_status = exec::run("ufw", ["status", "verbose"]).await.unwrap_or_default();
    let ufw_enabled = ufw_status.stdout.contains("Status: active");
    let rules = added_rules().await;

    let listening_ports = list_listening_ports().await;

    let active = exec::run("systemctl", ["is-active", "fail2ban"]).await.is_ok();
    let warnings = open_databases(&rules, &listening_ports, &Cards::read().await);
    Ok(Json(FirewallStatus {
        warnings,
        ufw_enabled,
        rules,
        listening_ports,
        fail2ban_active: active,
    }))
}

async fn list_listening_ports() -> Vec<ListeningPort> {
    let Ok(out) = exec::run("ss", ["-tulpnHl"]).await else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in out.stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let proto = match cols[0] {
            "tcp" | "tcp6" => "tcp",
            "udp" | "udp6" => "udp",
            _ => continue,
        };
        let local = cols[4];
        let Some((address, port_str)) = split_addr_port(local) else {
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        let process = cols
            .get(6)
            .map(|s| extract_process_name(s))
            .unwrap_or_default();
        let key = (proto.to_string(), address.clone(), port);
        if !seen.insert(key) {
            continue;
        }
        rows.push(ListeningPort {
            proto: proto.to_string(),
            address,
            port,
            process,
        });
    }
    rows.sort_by_key(|r| (r.port, r.proto.clone(), r.address.clone()));
    rows
}

fn split_addr_port(local: &str) -> Option<(String, String)> {
    let idx = local.rfind(':')?;
    let addr = local[..idx].trim_matches(|c| c == '[' || c == ']');
    let port = &local[idx + 1..];
    Some((addr.to_string(), port.to_string()))
}

fn extract_process_name(s: &str) -> String {
    let Some(start) = s.find("((\"") else {
        return String::new();
    };
    let rest = &s[start + 3..];
    let Some(end) = rest.find('"') else {
        return String::new();
    };
    rest[..end].to_string()
}

const DATABASE_PORTS: &[(u16, &str, &str)] = &[
    (3306, "tcp", "MariaDB / MySQL"),
    (5432, "tcp", "PostgreSQL"),
    (6379, "tcp", "Redis"),
    (9200, "tcp", "Elasticsearch"),
    (11211, "tcp", "Memcached"),
    (11211, "udp", "Memcached"),
    (27017, "tcp", "MongoDB"),
];

const PRIVATE_INTERFACES: &[&str] = &["lo", "docker", "br-", "tailscale", "wg", "veth", "virbr"];

fn database_on(port: u16, proto: &str) -> Option<&'static str> {
    DATABASE_PORTS
        .iter()
        .find(|(p, pr, _)| *p == port && *pr == proto)
        .map(|(_, _, service)| *service)
}

const APP_PORTS: &[(&str, &str)] = &[
    ("OpenSSH", "22"),
    ("Nginx Full", "80,443"),
    ("Nginx HTTP", "80"),
    ("Nginx HTTPS", "443"),
    ("Apache Full", "80,443"),
    ("Apache", "80"),
    ("Apache Secure", "443"),
    ("WWW Full", "80,443"),
    ("WWW", "80"),
    ("WWW Secure", "443"),
    ("Postfix", "25"),
    ("Postfix SMTPS", "465"),
    ("Postfix Submission", "587"),
    ("Dovecot POP3", "110"),
    ("Dovecot IMAP", "143"),
    ("Dovecot Secure IMAP", "993"),
    ("Dovecot Secure POP3", "995"),
];

#[derive(Default)]
struct Cards {
    public: Option<Vec<String>>,
}

impl Cards {
    async fn read() -> Cards {
        let mut public: Vec<String> = crate::server_ip::ipv4_devices()
            .await
            .into_iter()
            .filter(|(_, ip)| crate::server_ip::is_public_v4(ip))
            .chain(crate::server_ip::ipv6_devices().await.into_iter().filter(|(_, ip)| !crate::server_ip::is_ula(ip)))
            .map(|(card, _)| card)
            .collect();
        for family in ["-4", "-6"] {
            if let Ok(routes) = exec::run("ip", [family, "route", "show", "default"]).await {
                public.extend(cards_of_routes(&routes.stdout));
            }
        }
        Cards { public: Some(public).filter(|cards| !cards.is_empty()) }
    }

    fn is_public(&self, card: &str) -> bool {
        if PRIVATE_INTERFACES.iter().any(|p| card.starts_with(p)) {
            return false;
        }
        let Some(public) = &self.public else { return true };
        match card.strip_suffix('+') {
            Some(start) => public.iter().any(|c| c.starts_with(start)),
            None => public.iter().any(|c| c == card),
        }
    }
}

fn cards_of_routes(routes: &str) -> Vec<String> {
    let words: Vec<&str> = routes.split_whitespace().collect();
    words.windows(2).filter(|w| w[0] == "dev").map(|w| w[1].to_string()).collect()
}

struct Rule {
    args: Vec<String>,
    comment: Option<String>,
    opens: bool,
    interface: Option<String>,
    from_one: bool,
    long_form: bool,
    ports_at: Option<usize>,
    ports: Vec<(u16, u16)>,
    proto: Option<String>,
}

impl Rule {
    fn parse(line: &str) -> Option<Rule> {
        let mut args = crate::snapshot::import::ufw_args(line)?;
        let comment = match args.iter().position(|a| a == "comment") {
            Some(at) if at + 2 == args.len() => {
                let text = args.pop();
                args.pop();
                text
            }
            _ => None,
        };
        let opens = match args.first()?.as_str() {
            "allow" | "limit" => true,
            "deny" | "reject" => false,
            _ => return None,
        };
        if args.get(1).is_some_and(|a| a == "out") {
            return None;
        }
        let after = |key: &str| {
            args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned()
        };
        let app = |name: &str| APP_PORTS.iter().find(|(app, _)| *app == name).map(|(_, ports)| *ports);
        let to = args.iter().position(|a| a == "to");
        let ports_at = match to {
            Some(to) => (to + 2..args.len()).find(|i| matches!(args[i - 1].as_str(), "port" | "app")),
            None => (1..args.len()).find(|i| {
                !matches!(args[i - 1].as_str(), "from" | "on" | "port" | "proto")
                    && (args[*i].starts_with(|c: char| c.is_ascii_digit()) || app(&args[*i]).is_some())
            }),
        };
        let (list, inline) = match ports_at.map(|i| args[i].as_str()) {
            None => ("", None),
            Some(spec) => match app(spec) {
                Some(ports) => (ports, Some("tcp")),
                None => spec.split_once('/').map_or((spec, None), |(l, p)| (l, Some(p))),
            },
        };
        let ports = list
            .split(',')
            .filter_map(|p| {
                let (from, to) = p.split_once(':').unwrap_or((p, p));
                Some((from.parse().ok()?, to.parse().ok()?))
            })
            .collect();
        let proto = inline.map(str::to_string).or_else(|| after("proto")).filter(|p| p != "any");
        let from = after("from");
        Some(Rule {
            opens,
            interface: after("on"),
            from_one: from.as_deref().is_some_and(|a| !matches!(a, "any" | "0.0.0.0/0" | "::/0")),
            long_form: from.is_some() || to.is_some(),
            ports_at,
            ports,
            proto,
            comment,
            args,
        })
    }

    fn covers(&self, port: u16, proto: &str) -> bool {
        self.ports.iter().any(|(from, to)| (*from..=*to).contains(&port))
            && self.proto.as_deref().is_none_or(|p| p == proto)
    }

    fn is_plain(&self) -> bool {
        !self.long_form && self.interface.is_none()
    }

    fn only(&self, port: u16) -> bool {
        self.ports == [(port, port)]
    }

    fn is_for_every_port(&self) -> bool {
        self.ports_at.is_none() && !self.is_plain()
    }

    fn is_public(&self, cards: &Cards) -> bool {
        !self.from_one && self.interface.as_ref().is_none_or(|card| cards.is_public(card))
    }

    fn undo(&self) -> Vec<String> {
        [vec!["delete".to_string()], self.args.clone()].concat()
    }

    fn for_port(&self, port: u16) -> Option<Vec<String>> {
        let at = self.ports_at?;
        let mut args = self.args.clone();
        if self.long_form {
            args[at - 1] = "port".into();
            args[at] = port.to_string();
            if !args.iter().any(|a| a == "proto") {
                args.extend(["proto".to_string(), "tcp".to_string()]);
            }
        } else {
            args[at] = format!("{port}/tcp");
        }
        if let Some(text) = &self.comment {
            args.extend(["comment".to_string(), text.clone()]);
        }
        Some(args)
    }
}

fn public_rule(line: &str, cards: &Cards) -> Option<Rule> {
    let mut rule = Rule::parse(line).filter(|r| r.is_public(cards))?;
    if rule.ports_at.is_none() {
        if !rule.is_for_every_port() {
            return None;
        }
        rule.ports = vec![(0, 65535)];
    }
    Some(rule)
}

async fn added_rules() -> Vec<String> {
    let out = exec::run("ufw", ["show", "added"]).await.unwrap_or_default();
    out.stdout.lines().filter(|l| l.starts_with("ufw ")).map(str::to_string).collect()
}

fn still_open<'a>(rules: &'a [String], port: u16, proto: &str, cards: &Cards) -> Option<&'a String> {
    rules
        .iter()
        .find_map(|text| public_rule(text, cards).filter(|r| r.covers(port, proto)).map(|r| (r.opens, text)))
        .filter(|(opens, _)| *opens)
        .map(|(_, text)| text)
}

fn plan_deny(rules: &[String], port: u16, proto: &str, cards: &Cards) -> Vec<Vec<String>> {
    let target = format!("{port}/{proto}");
    let words = |action: &str, spec: String| vec![action.to_string(), spec];
    let public: Vec<Rule> = rules.iter().filter_map(|text| public_rule(text, cards)).collect();
    let mut pieces = Vec::new();
    let mut deletes = Vec::new();
    for (at, rule) in public.iter().enumerate() {
        if !rule.covers(port, proto) {
            continue;
        }
        let replaced = rule.is_plain() && rule.only(port) && rule.proto.as_deref() == Some(proto);
        if !rule.opens || replaced {
            break;
        }
        let protos: Vec<&str> = match rule.proto.as_deref() {
            Some(p) => vec![p],
            None => vec!["tcp", "udp"],
        };
        let mut keep = Vec::new();
        for p in protos {
            for (from, to) in &rule.ports {
                if p != proto || !(*from..=*to).contains(&port) {
                    keep.push((*from, *to, p));
                    continue;
                }
                if *from < port {
                    keep.push((*from, port - 1, p));
                }
                if port < *to {
                    keep.push((port + 1, *to, p));
                }
            }
        }
        let same = |r: &Rule, (from, to, p): &(u16, u16, &str)| {
            r.is_plain() && r.ports == [(*from, *to)] && r.proto.as_deref() == Some(*p)
        };
        let blocked_later = public[at + 1..].iter().any(|r| {
            !r.opens
                && keep.iter().any(|k| {
                    !same(r, k)
                        && r.proto.as_deref().is_none_or(|p| p == k.2)
                        && r.ports.iter().any(|(from, to)| *from <= k.1 && k.0 <= *to)
                })
        });
        if !keep.is_empty() && (!rule.is_plain() || blocked_later) {
            continue;
        }
        for (from, to, p) in keep {
            let spec = if from == to { format!("{from}/{p}") } else { format!("{from}:{to}/{p}") };
            let mut args = words(&rule.args[0], spec);
            if let Some(comment) = &rule.comment {
                args.extend(["comment".to_string(), comment.clone()]);
            }
            pieces.push(args);
        }
        deletes.push(rule.undo());
    }
    [vec![words("deny", target)], pieces, deletes].concat()
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct SshPortRules {
    add: Vec<Vec<String>>,
    take_back: Vec<Vec<String>>,
    drop_old: Vec<Vec<String>>,
}

fn plan_ssh_port(lines: &[String], active: bool, old: u16, new: u16) -> Result<SshPortRules, String> {
    let known: Vec<(&String, Rule)> = lines.iter().filter_map(|l| Some((l, Rule::parse(l)?))).collect();
    let mut plan = SshPortRules::default();
    let mut add = |args: Vec<String>| {
        let bare = Rule::parse(&format!("ufw {}", quoted(&args))).map(|r| r.args).unwrap_or_default();
        if bare.is_empty() || plan.add.contains(&args) || known.iter().any(|(_, r)| r.args == bare) {
            return;
        }
        let other_action = known.iter().find(|(_, r)| r.args[1..] == bare[1..]);
        plan.take_back.push(match other_action {
            Some((_, rule)) => rule.args.clone(),
            None => [vec!["delete".to_string()], bare].concat(),
        });
        plan.add.push(args);
    };
    let about_old: Vec<&Rule> = known.iter().map(|(_, r)| r).filter(|r| r.covers(old, "tcp")).collect();
    for rule in &about_old {
        if let Some(args) = rule.for_port(new) {
            add(args);
        }
    }
    if about_old.is_empty() && !active {
        add(vec!["allow".into(), format!("{new}/tcp")]);
    }
    if about_old.is_empty() && active {
        let unread = |r: &Rule| r.opens && r.ports.is_empty() && !r.is_for_every_port();
        if !known.iter().any(|(_, r)| r.opens && (r.is_for_every_port() || r.covers(new, "tcp"))) {
            if let Some((line, _)) = known.iter().find(|(_, r)| unread(r)) {
                return Err((*line).clone());
            }
        }
    }
    plan.drop_old = about_old.iter().filter(|r| r.opens && r.only(old)).map(|r| r.undo()).collect();
    Ok(plan)
}

fn quoted(args: &[String]) -> String {
    args.iter().map(|a| format!("'{a}'")).collect::<Vec<_>>().join(" ")
}

impl SshPortRules {
    pub(crate) async fn open_new(old: u16, new: u16) -> AgentResult<SshPortRules> {
        let Ok(status) = exec::run("ufw", ["status"]).await else {
            return Ok(SshPortRules::default());
        };
        let active = status.stdout.contains("Status: active");
        let before = added_rules().await;
        let mut plan = plan_ssh_port(&before, active, old, new).map_err(|rule| {
            AgentError::Invalid(format!(
                "the SSH port was not changed: the panel cannot tell which ports the firewall rule \"{rule}\" \
                 opens. Allow port {new} on the Firewall page first, or change that rule in the terminal."
            ))
        })?;
        for (done, args) in plan.add.iter().enumerate() {
            if let Err(e) = exec::run("ufw", args).await {
                plan.take_back.truncate(done);
                plan.close_new().await;
                return Err(AgentError::Other(anyhow::anyhow!(
                    "the firewall did not accept the rules for port {new}, so the SSH port was not changed: {e}"
                )));
            }
        }
        let cards = Cards::read().await;
        if active
            && rule_for_ssh(&before, old, &cards).is_some()
            && rule_for_ssh(&added_rules().await, new, &cards).is_none()
        {
            plan.close_new().await;
            return Err(AgentError::Conflict(format!(
                "a firewall rule blocks port {new}, so the SSH port was not changed. Remove that rule first."
            )));
        }
        Ok(plan)
    }

    pub(crate) async fn close_new(&self) {
        for args in self.take_back.iter().rev() {
            let _ = exec::run("ufw", args).await;
        }
    }

    pub(crate) async fn close_old(&self) {
        for args in &self.drop_old {
            let _ = exec::run("ufw", args).await;
        }
    }
}

fn rule_for_ssh<'a>(rules: &'a [String], port: u16, cards: &Cards) -> Option<&'a String> {
    const LOCAL: &[&str] = &["lo", "docker", "br-", "veth", "virbr"];
    rules
        .iter()
        .filter_map(|l| Some((l, Rule::parse(l)?)))
        .filter(|(_, r)| r.covers(port, "tcp"))
        .filter(|(_, r)| !r.interface.as_ref().is_some_and(|i| LOCAL.iter().any(|p| i.starts_with(p))))
        .find(|(_, r)| r.opens || r.is_public(cards))
        .filter(|(_, r)| r.opens)
        .map(|(l, _)| l)
}

fn open_databases(rules: &[String], listening: &[ListeningPort], cards: &Cards) -> Vec<OpenDatabase> {
    let mut out: Vec<OpenDatabase> = Vec::new();
    for (port, proto, service) in DATABASE_PORTS {
        let Some(rule) = still_open(rules, *port, proto, cards) else { continue };
        if out.iter().any(|w| w.port == *port) {
            continue;
        }
        let reachable = listening.iter().any(|l| {
            l.port == *port && l.proto == *proto && !l.address.starts_with("127.") && l.address != "::1"
        });
        let now = if reachable {
            "It listens on a public address now, so anyone on the internet can try to log in."
        } else {
            "Nothing listens there on a public address now, but the port is open the moment something does."
        };
        out.push(OpenDatabase {
            port: *port,
            service,
            rule: rule.clone(),
            reachable,
            message: format!(
                "Port {port} ({service}) is allowed from anywhere. {now} Block it here; apps on this server do not need the rule."
            ),
        });
    }
    out
}

pub async fn allow(Json(req): Json<PortReq>) -> AgentResult<Json<OkResponse>> {
    validate_proto(&req.proto)?;
    if let (Some(service), false) = (database_on(req.port, &req.proto), req.force) {
        return Err(AgentError::Conflict(format!(
            "port {}/{} is the {service} port. Allowing it lets anyone on the internet try to log in to the database; apps on this server do not need it.",
            req.port, req.proto
        )));
    }
    exec::run("ufw", ["allow", &format!("{}/{}", req.port, req.proto)]).await?;
    Ok(Json(OkResponse::default()))
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SshFrom {
    #[default]
    Ask,
    Anywhere,
    Rules,
}

#[derive(Deserialize)]
pub struct EnableQuery {
    #[serde(default)]
    ssh_from: SshFrom,
}

fn ssh_ports_to_open(
    rules: &[String],
    ports: &[u16],
    from: SshFrom,
    cards: &Cards,
) -> Result<Vec<u16>, String> {
    let mut open = Vec::new();
    for port in ports {
        match rule_for_ssh(rules, *port, cards) {
            Some(_) if still_open(rules, *port, "tcp", cards).is_some() => {}
            Some(rule) if from == SshFrom::Ask => {
                return Err(format!(
                    "Only the firewall rule \"{rule}\" lets SSH in on port {port}. Once the firewall is on, \
                     nobody can log in over SSH from anywhere else."
                ));
            }
            Some(_) if from == SshFrom::Rules => {}
            _ => open.push(*port),
        }
    }
    Ok(open)
}

pub async fn enable_ufw(Query(q): Query<EnableQuery>) -> AgentResult<Json<OkResponse>> {
    let ports = crate::handlers::ssh::effective_ports().await;
    let open = ssh_ports_to_open(&added_rules().await, &ports, q.ssh_from, &Cards::read().await)
        .map_err(AgentError::Conflict)?;
    for port in open {
        let _ = exec::run("ufw", ["allow", &format!("{port}/tcp")]).await;
    }
    exec::run("ufw", ["--force", "enable"]).await?;
    Ok(Json(OkResponse::default()))
}

fn deny_lockout(port: u16, proto: &str, ssh_ports: &[u16]) -> Option<String> {
    if proto != "tcp" {
        return None;
    }
    let what = if ssh_ports.contains(&port) {
        "is the SSH port. Denying it locks you out of SSH."
    } else {
        match port {
            80 => {
                "is HTTP: the panel, every site and certificate renewal use it. \
                 Denying it cuts them off."
            }
            443 => {
                "is HTTPS: the panel and every site use it. \
                 Denying it cuts them off, this panel included."
            }
            _ => return None,
        }
    };
    Some(format!("port {port}/tcp {what}"))
}

pub async fn deny(Json(req): Json<PortReq>) -> AgentResult<Json<OkResponse>> {
    validate_proto(&req.proto)?;
    if !req.force {
        let ssh_ports = crate::handlers::ssh::effective_ports().await;
        if let Some(why) = deny_lockout(req.port, &req.proto, &ssh_ports) {
            return Err(AgentError::Conflict(why));
        }
    }
    let in_the_way = |rule: &str| {
        AgentError::Invalid(format!(
            "port {}/{} is still open: the firewall rule \"{rule}\" also opens other ports, so it was \
             left alone. Change that rule in the terminal, then deny the port again.",
            req.port, req.proto
        ))
    };
    let cards = Cards::read().await;
    for args in plan_deny(&added_rules().await, req.port, &req.proto, &cards) {
        exec::run("ufw", args).await?;
    }
    if let Some(rule) = still_open(&added_rules().await, req.port, &req.proto, &cards) {
        return Err(in_the_way(rule));
    }
    Ok(Json(OkResponse::default()))
}

pub async fn jails() -> AgentResult<Json<Vec<JailRow>>> {
    let out = exec::run("fail2ban-client", ["status"]).await?;
    let mut rows = Vec::new();
    for jail in parse_jail_list(&out.stdout) {
        let detail = match exec::run("fail2ban-client", ["status", jail]).await {
            Ok(o) => o.stdout,
            Err(_) => continue,
        };
        let banned = parse_field_list(&detail, "Banned IP list:");
        let total_failed = parse_field_int(&detail, "Total failed:");
        rows.push(JailRow {
            name: jail.to_string(),
            banned,
            total_failed,
        });
    }
    Ok(Json(rows))
}

fn parse_jail_list(status: &str) -> Vec<&str> {
    status
        .lines()
        .find(|l| l.contains("Jail list:"))
        .and_then(|l| l.split(':').nth(1))
        .map(|s| s.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

async fn require_running_jail(jail: &str) -> AgentResult<()> {
    validate_jail(jail)?;
    let out = exec::run("fail2ban-client", ["status"]).await?;
    if !parse_jail_list(&out.stdout).contains(&jail) {
        return Err(AgentError::Invalid(format!("fail2ban has no jail named {jail}")));
    }
    Ok(())
}

pub async fn unban(Json(req): Json<UnbanReq>) -> AgentResult<Json<OkResponse>> {
    require_running_jail(&req.jail).await?;
    if !is_valid_ip(&req.ip) {
        return Err(AgentError::Invalid("invalid ip".into()));
    }
    exec::run("fail2ban-client", ["set", &req.jail, "unbanip", &req.ip]).await?;
    Ok(Json(OkResponse::default()))
}

async fn banned_in(jail: &str) -> AgentResult<Vec<String>> {
    let out = exec::run("fail2ban-client", ["status", jail]).await?;
    Ok(parse_field_list(&out.stdout, "Banned IP list:"))
}

pub async fn unban_all(Json(req): Json<UnbanAllReq>) -> AgentResult<Json<OkResponse>> {
    require_running_jail(&req.jail).await?;
    let banned = banned_in(&req.jail).await?;
    for some in banned.chunks(100) {
        let mut args = vec!["set", &req.jail, "unbanip"];
        args.extend(some.iter().map(String::as_str));
        exec::run("fail2ban-client", args).await?;
    }
    let left = banned_in(&req.jail).await?;
    if banned.iter().any(|ip| left.contains(ip)) {
        return Err(AgentError::Other(anyhow::anyhow!("some addresses are still blocked. Try again in a moment.")));
    }
    exec::run("systemctl", ["restart", "fail2ban"]).await?;
    Ok(Json(OkResponse::default()))
}

pub async fn failed_by_ip(Path(jail): Path<String>) -> AgentResult<Json<Vec<FailedByIp>>> {
    validate_jail(&jail)?;
    let mut content = String::new();
    for path in ["/var/log/fail2ban.log", "/var/log/fail2ban.log.1"] {
        if let Ok(s) = tokio::fs::read_to_string(path).await {
            content.push_str(&s);
            content.push('\n');
        }
    }
    let needle = format!("[{jail}] Found ");
    let mut counts: HashMap<String, (u32, String)> = HashMap::new();
    for line in content.lines() {
        let Some(idx) = line.find(&needle) else {
            continue;
        };
        let rest = &line[idx + needle.len()..];
        let ip = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if ip.is_empty() || !is_valid_ip(&ip) {
            continue;
        }
        let ts = line.get(0..19).unwrap_or("").to_string();
        let entry = counts.entry(ip).or_insert((0, ts.clone()));
        entry.0 += 1;
        if ts > entry.1 {
            entry.1 = ts;
        }
    }
    let mut rows: Vec<FailedByIp> = counts
        .into_iter()
        .map(|(ip, (attempts, last_seen))| FailedByIp { ip, attempts, last_seen })
        .collect();
    rows.sort_by(|a, b| b.attempts.cmp(&a.attempts).then_with(|| b.last_seen.cmp(&a.last_seen)));
    rows.truncate(100);
    Ok(Json(rows))
}

const OPERATOR_IGNOREIP_PATH: &str = "/etc/fail2ban/jail.d/zz-vps-panel-operator.conf";

const POLICY_PATH: &str = "/etc/fail2ban/jail.d/zzz-vps-panel-policy.conf";

const KNOWN_JAILS: &[&str] = &["sshd", "postfix-sasl", "dovecot"];

const RETIRED_JAILS: &[&str] = &["nginx-http-auth", "nginx-limit-req"];

#[derive(Deserialize)]
pub struct Fail2banPolicyReq {
    pub bantime: String,
    pub findtime: String,
    pub maxretry: u32,
    pub jails: Vec<String>,
}

pub async fn set_fail2ban_policy(
    Json(req): Json<Fail2banPolicyReq>,
) -> AgentResult<Json<OkResponse>> {
    let body = policy_body(&req)?;
    apply_fail2ban_file(POLICY_PATH, &body).await?;
    Ok(Json(OkResponse::default()))
}

async fn apply_fail2ban_file(path: &str, body: &str) -> AgentResult<()> {
    let path = std::path::Path::new(path);
    let before = tokio::fs::read(path).await.ok();
    fs_atomic::write(path, body.as_bytes(), 0o644).await?;
    if exec::run("systemctl", ["is-active", "--quiet", "fail2ban"]).await.is_err() {
        return Ok(());
    }
    let accepted = exec::run("fail2ban-client", ["-t"]).await.is_ok();
    if accepted && exec::run("systemctl", ["reload", "fail2ban"]).await.is_ok() {
        return Ok(());
    }
    if !accepted {
        match &before {
            Some(old) => fs_atomic::write(path, old, 0o644).await?,
            None => fs_atomic::remove_if_exists(path).await?,
        }
        if exec::run("fail2ban-client", ["-t"]).await.is_ok() {
            return Err(AgentError::Other(anyhow::anyhow!(
                "fail2ban did not accept the new settings, so the ones before stay in use."
            )));
        }
        fs_atomic::write(path, body.as_bytes(), 0o644).await?;
    }
    Err(AgentError::Other(anyhow::anyhow!(
        "fail2ban did not load the new settings. Another fail2ban file on this server may have a mistake: \
         look at the log of fail2ban, correct it, then save again."
    )))
}

fn policy_body(req: &Fail2banPolicyReq) -> AgentResult<String> {
    validate_duration(&req.bantime, "bantime")?;
    validate_duration(&req.findtime, "findtime")?;
    if !(1..=1000).contains(&req.maxretry) {
        return Err(AgentError::Invalid("maxretry must be 1..=1000".into()));
    }
    for j in &req.jails {
        if !KNOWN_JAILS.contains(&j.as_str()) && !RETIRED_JAILS.contains(&j.as_str()) {
            return Err(AgentError::Invalid(format!(
                "unknown jail {j:?}; the panel manages {}",
                KNOWN_JAILS.join(", ")
            )));
        }
    }

    let mut body = String::new();
    body.push_str(
        "# vps-panel operator policy.\n\
         # Written by the first-run setup wizard / Settings page. Edits here will\n\
         # be overwritten on the next save from the panel UI.\n\
         #\n\
         # Sorts after zz-vps-panel.conf (base) and zz-vps-panel-operator.conf\n\
         # (ignoreip mirror) so these [DEFAULT] values win over the base file's\n\
         # defaults but do not clobber the dovecot per-jail overrides.\n",
    );
    body.push_str("\n[DEFAULT]\n");
    body.push_str(&format!("bantime = {}\n", req.bantime));
    body.push_str(&format!("findtime = {}\n", req.findtime));
    body.push_str(&format!("maxretry = {}\n", req.maxretry));

    for jail in KNOWN_JAILS {
        let on = req.jails.iter().any(|j| j == jail);
        body.push_str(&format!("\n[{jail}]\nenabled = {}\n", if on { "true" } else { "false" }));
    }
    Ok(body)
}

fn validate_duration(s: &str, label: &str) -> AgentResult<()> {
    if s.is_empty() || s.len() > 16 {
        return Err(AgentError::Invalid(format!("{label} must be 1..=16 chars")));
    }
    let (num, unit) = match s.chars().last() {
        Some(c) if c.is_ascii_alphabetic() => (&s[..s.len() - 1], Some(c)),
        _ => (s, None),
    };
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
        return Err(AgentError::Invalid(format!("{label} must be a positive integer (with optional s/m/h/d/w suffix)")));
    }
    if let Some(u) = unit {
        if !matches!(u, 's' | 'm' | 'h' | 'd' | 'w') {
            return Err(AgentError::Invalid(format!(
                "{label} suffix must be one of s, m, h, d, w"
            )));
        }
    }
    Ok(())
}

pub async fn sync_operator_ignoreip(
    State(state): State<AppState>,
) -> AgentResult<Json<OkResponse>> {
    let mut ignoreip = String::from("127.0.0.0/8 ::1 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16");
    for entry in read_operator_allowlist(&state.panel_db) {
        ignoreip.push(' ');
        ignoreip.push_str(&entry);
    }
    let body = format!(
        "[dovecot]\n\
         # Operator's panel.ip_allowlist mirrored from panel.db. Regenerated by\n\
         # the agent whenever the panel writes the setting. Prevents the operator\n\
         # from locking themselves out via fail2ban while debugging mail clients.\n\
         # Targets the [dovecot] jail (not [DEFAULT]) because fail2ban's jail-\n\
         # specific ignoreip supersedes the default rather than merging.\n\
         ignoreip = {ignoreip}\n"
    );
    apply_fail2ban_file(OPERATOR_IGNOREIP_PATH, &body).await?;
    Ok(Json(OkResponse::default()))
}

fn read_operator_allowlist(db: &crate::db::PanelDb) -> Vec<String> {
    let raw: String = db
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'panel.ip_allowlist'",
                [],
                |row| row.get::<_, String>(0),
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(String::new()),
                other => Err(other),
            })
        })
        .ok()
        .unwrap_or_default();
    allowlist_entries(&raw)
}

fn allowlist_entries(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
    {
        match crate::handlers::panel_access::parse_entry(entry) {
            Some(e) => {
                if !out.contains(&e) {
                    out.push(e);
                }
            }
            None => tracing::warn!(
                ?entry,
                "panel.ip_allowlist entry is not an IP address or CIDR range; \
                 left out of fail2ban's ignoreip"
            ),
        }
    }
    out
}

fn validate_proto(s: &str) -> AgentResult<()> {
    if matches!(s, "tcp" | "udp") {
        Ok(())
    } else {
        Err(AgentError::Invalid("proto must be tcp or udp".into()))
    }
}

fn validate_jail(s: &str) -> AgentResult<()> {
    let re = regex::Regex::new(r"^[a-zA-Z0-9_.-]{1,64}$").unwrap();
    if !re.is_match(s) {
        return Err(AgentError::Invalid("invalid jail name".into()));
    }
    Ok(())
}

fn is_valid_ip(s: &str) -> bool {
    s.parse::<std::net::IpAddr>().is_ok()
}

fn parse_field_list(content: &str, key: &str) -> Vec<String> {
    content
        .lines()
        .find_map(|l| l.split_once(key))
        .map(|(_, s)| {
            s.split_whitespace()
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_field_int(content: &str, key: &str) -> i64 {
    content
        .lines()
        .find(|l| l.contains(key))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{
        allow, database_on, open_databases, parse_field_int, parse_field_list, AgentError, Cards, Json, ListeningPort, PortReq,
    };

    #[test]
    fn database_ports_allowed_from_anywhere_are_reported() {
        let listen = |address: &str, port| ListeningPort {
            proto: "tcp".into(),
            address: address.into(),
            port,
            process: String::new(),
        };
        let ports = |rules: &[&str]| -> Vec<u16> {
            let rules: Vec<String> = rules.iter().map(|r| r.to_string()).collect();
            open_databases(&rules, &[], &Cards::default()).iter().map(|w| w.port).collect()
        };
        assert_eq!(ports(&["ufw allow 22/tcp", "ufw allow 443/tcp", "ufw allow 3307/tcp"]), [0u16; 0]);
        assert_eq!(ports(&["ufw allow 3306/tcp"]), [3306]);
        assert_eq!(ports(&["ufw allow 5432"]), [5432]);
        assert_eq!(ports(&["ufw limit 6379/tcp comment 'cache'"]), [6379]);
        assert_eq!(ports(&["ufw allow 3306,5432/tcp"]), [3306, 5432]);
        assert_eq!(ports(&["ufw allow 9000:9300/tcp"]), [9200]);
        assert_eq!(ports(&["ufw allow from any to any port 27017 proto tcp"]), [27017]);
        assert_eq!(ports(&["ufw allow in on eth0 to any port 3306 proto tcp"]), [3306]);
        assert_eq!(ports(&["ufw allow 11211/udp"]), [11211]);
        assert_eq!(ports(&["ufw allow 3306/udp"]), [0u16; 0]);

        for private in [
            "ufw allow in on docker0 to any port 3306 proto tcp",
            "ufw allow in on tailscale0 to any port 5432",
            "ufw allow from 10.0.0.0/8 to any port 3306 proto tcp",
            "ufw allow from 203.0.113.7 to any port 5432",
            "ufw allow from 203.0.113.7",
            "ufw allow out 3306/tcp",
            "ufw deny 3306/tcp",
        ] {
            assert_eq!(ports(&[private]), [0u16; 0], "{private}");
        }
        assert_eq!(ports(&["ufw deny 3306/tcp", "ufw allow 3306"]), [0u16; 0]);
        assert_eq!(ports(&["ufw allow 3306", "ufw deny 3306/tcp"]), [3306]);

        let rules = vec!["ufw allow 3306/tcp".to_string()];
        assert!(!open_databases(&rules, &[listen("127.0.0.1", 3306)], &Cards::default())[0].reachable);
        assert!(open_databases(&rules, &[listen("0.0.0.0", 3306)], &Cards::default())[0].reachable);
    }

    #[tokio::test]
    async fn a_database_port_is_not_opened_to_everyone_without_a_confirmation() {
        let req = PortReq { port: 3306, proto: "tcp".into(), force: false };
        assert!(matches!(allow(Json(req)).await, Err(AgentError::Conflict(_))));
        assert_eq!(database_on(8080, "tcp"), None);
        assert_eq!(database_on(3306, "udp"), None);
    }

    #[test]
    fn denying_the_ssh_or_web_ports_needs_force() {
        use super::deny_lockout;
        let ssh = [2222];
        assert!(deny_lockout(2222, "tcp", &ssh).unwrap().contains("SSH"));
        assert!(deny_lockout(22, "tcp", &ssh).is_none());
        assert!(deny_lockout(80, "tcp", &ssh).unwrap().contains("HTTP"));
        assert!(deny_lockout(443, "tcp", &ssh).unwrap().contains("HTTPS"));
        assert!(deny_lockout(2222, "udp", &ssh).is_none());
        assert!(deny_lockout(443, "udp", &ssh).is_none());
        assert!(deny_lockout(3306, "tcp", &ssh).is_none());

        let req: PortReq = serde_json::from_str(r#"{"port":22}"#).unwrap();
        assert!(!req.force && req.proto == "tcp");
        let req: PortReq = serde_json::from_str(r#"{"port":22,"proto":"tcp","force":true}"#).unwrap();
        assert!(req.force);
    }

    fn policy(jails: &[&str]) -> super::Fail2banPolicyReq {
        super::Fail2banPolicyReq {
            bantime: "1h".into(),
            findtime: "10m".into(),
            maxretry: 5,
            jails: jails.iter().map(|j| j.to_string()).collect(),
        }
    }

    #[test]
    fn policy_only_takes_the_jails_the_panel_knows() {
        use super::policy_body;
        let body = policy_body(&policy(&["sshd", "dovecot"])).unwrap();
        assert!(body.contains("\n[sshd]\nenabled = true\n"));
        assert!(body.contains("\n[postfix-sasl]\nenabled = false\n"));
        assert!(body.contains("\n[dovecot]\nenabled = true\n"));
        assert_eq!(body.matches("[DEFAULT]").count(), 2);
        assert_eq!(body.matches("enabled").count(), 3);

        for bad in ["DEFAULT", "INCLUDES", "default", "recidive", "sshd]\n[DEFAULT", ""] {
            assert!(policy_body(&policy(&["sshd", bad])).is_err(), "{bad:?}");
        }
        let body = policy_body(&policy(&["sshd", "nginx-http-auth"])).unwrap();
        assert!(!body.contains("nginx"));
    }

    #[test]
    fn running_jails_from_the_status_output() {
        use super::parse_jail_list;
        let status = "Status\n|- Number of jail:\t3\n`- Jail list:\tdovecot, postfix-sasl, sshd\n";
        assert_eq!(parse_jail_list(status), vec!["dovecot", "postfix-sasl", "sshd"]);
        assert!(!parse_jail_list(status).contains(&"logtarget"));
        assert!(parse_jail_list("Status\n|- Number of jail:\t0\n`- Jail list:\t\n").is_empty());
        assert!(parse_jail_list("").is_empty());
    }

    #[test]
    fn trusted_ips_that_are_not_addresses_stay_out_of_ignoreip() {
        use super::allowlist_entries;
        assert_eq!(
            allowlist_entries("203.0.113.7, 10.1.0.0/16,2001:DB8::/32"),
            vec!["203.0.113.7", "10.1.0.0/16", "2001:db8::/32"]
        );
        assert_eq!(
            allowlist_entries("203.0.113.7,\nexample.com, 198.51.100.0/24 [sshd], 1.2.3.4/33, 203.0.113.7"),
            vec!["203.0.113.7", "198.51.100.0/24"]
        );
        assert!(allowlist_entries("").is_empty());
        assert!(allowlist_entries(" , ").is_empty());
    }

    const JAIL_STATUS: &str = "Status for the jail: sshd\n\
        |- Filter\n\
        |  |- Currently failed:\t1\n\
        |  |- Total failed:\t42\n\
        |  `- Journal matches:\t_SYSTEMD_UNIT=ssh.service + _COMM=sshd\n\
        `- Actions\n\
        \x20  |- Currently banned:\t2\n\
        \x20  |- Total banned:\t5\n\
        \x20  `- Banned IP list:\t203.0.113.7 2001:db8::1\n";

    #[test]
    fn banned_list_keeps_ipv6_addresses_whole() {
        assert_eq!(
            parse_field_list(JAIL_STATUS, "Banned IP list:"),
            vec!["203.0.113.7".to_string(), "2001:db8::1".to_string()]
        );
        assert_eq!(parse_field_int(JAIL_STATUS, "Total failed:"), 42);
        assert!(parse_field_list("no such line\n", "Banned IP list:").is_empty());
    }

    fn lines(rules: &[&str]) -> Vec<String> {
        rules.iter().map(|r| r.to_string()).collect()
    }

    fn joined(steps: &[Vec<String>]) -> Vec<String> {
        steps.iter().map(|s| s.join(" ")).collect()
    }

    #[test]
    fn a_denied_port_closes_whatever_public_rule_opened_it() {
        let plan = |rules: &[&str], port, proto| {
            joined(&super::plan_deny(&lines(rules), port, proto, &Cards::default()))
        };
        assert_eq!(plan(&[], 8080, "tcp"), ["deny 8080/tcp"]);
        assert_eq!(plan(&["ufw allow 8080/tcp comment 'app'"], 8080, "tcp"), ["deny 8080/tcp"]);
        assert_eq!(
            plan(&["ufw allow 'Nginx Full'"], 443, "tcp"),
            ["deny 443/tcp", "allow 80/tcp", "delete allow Nginx Full"]
        );
        assert_eq!(
            plan(&["ufw allow 3306"], 3306, "tcp"),
            ["deny 3306/tcp", "allow 3306/udp", "delete allow 3306"]
        );
        assert_eq!(
            plan(&["ufw limit 9000:9300/tcp comment 'x y'"], 9200, "tcp"),
            [
                "deny 9200/tcp",
                "limit 9000:9199/tcp comment x y",
                "limit 9201:9300/tcp comment x y",
                "delete limit 9000:9300/tcp"
            ]
        );
        assert_eq!(
            plan(&["ufw allow in on eth0 to any port 3306 proto tcp"], 3306, "tcp"),
            ["deny 3306/tcp", "delete allow in on eth0 to any port 3306 proto tcp"]
        );
    }

    #[test]
    fn a_denied_port_leaves_private_rules_and_rules_for_other_ports_alone_owner_2026_12_23() {
        let plan = |rules: &[&str], port, proto| joined(&super::plan_deny(&lines(rules), port, proto, &Cards::default()));
        for kept in [
            "ufw allow in on docker0 to any port 3306 proto tcp",
            "ufw allow in on tailscale0",
            "ufw allow from 203.0.113.7 to any port 3306",
            "ufw allow 3307/tcp",
            "ufw allow 3306/udp",
            "ufw allow out 3306/tcp",
            "ufw route allow 3306/tcp",
        ] {
            assert_eq!(plan(&[kept], 3306, "tcp"), ["deny 3306/tcp"], "{kept}");
        }
        assert_eq!(plan(&["ufw deny 3306/tcp", "ufw allow 3306"], 3306, "tcp"), ["deny 3306/tcp"]);
        for left in [
            &["ufw allow in on eth0"][..],
            &["ufw allow in on eth0 to any port 80,3306 proto tcp"],
            &["ufw allow 3000:4000/tcp", "ufw deny 3500/tcp"],
        ] {
            assert_eq!(plan(left, 3306, "tcp"), ["deny 3306/tcp"], "{left:?}");
            assert_eq!(super::still_open(&lines(left), 3306, "tcp", &Cards::default()).unwrap(), left[0]);
        }
    }

    #[test]
    fn a_card_without_a_public_address_or_the_default_route_is_private() {
        let cards = Cards { public: Some(vec!["eth0".to_string()]) };
        let whole = "ufw allow in on ens10";
        let one = "ufw allow in on ens10 to any port 3306 proto tcp";
        let plan = |rules: &[&str], port| joined(&super::plan_deny(&lines(rules), port, "tcp", &cards));
        assert_eq!(plan(&["ufw allow 22/tcp", whole, "ufw allow 8080/tcp"], 8080), ["deny 8080/tcp"]);
        assert_eq!(plan(&[one, "ufw allow 3306/tcp"], 3306), ["deny 3306/tcp"]);
        assert_eq!(
            plan(&["ufw allow in on eth0 to any port 3306 proto tcp"], 3306),
            ["deny 3306/tcp", "delete allow in on eth0 to any port 3306 proto tcp"]
        );
        assert_eq!(
            plan(&["ufw allow in on eth0", "ufw allow in on eth0 to any port 3306 proto tcp"], 3306),
            ["deny 3306/tcp", "delete allow in on eth0 to any port 3306 proto tcp"]
        );
        for rule in [whole, one, "ufw allow in on ens+ to any port 3306"] {
            assert!(super::still_open(&lines(&[rule]), 3306, "tcp", &cards).is_none(), "{rule}");
        }
        assert!(super::still_open(&lines(&["ufw allow in on eth+"]), 3306, "tcp", &cards).is_some());
        let routes = "default via 192.0.2.1 dev eth0 proto static\ndefault\n\tnexthop via 192.0.2.9 dev eth1 weight 1\n";
        assert_eq!(super::cards_of_routes(routes), ["eth0", "eth1"]);
    }

    #[test]
    fn turning_the_firewall_on_asks_when_a_rule_limits_who_can_use_ssh() {
        use super::SshFrom::{Anywhere, Ask, Rules};
        let open = |rules: &[&str], from| {
            super::ssh_ports_to_open(&lines(rules), &[22], from, &Cards { public: Some(vec!["eth0".into()]) })
        };
        for limited in ["ufw allow from 203.0.113.0/24 to any port 22", "ufw allow in on ens10 to any port 22"] {
            assert!(open(&[limited], Ask).unwrap_err().contains(limited));
            assert_eq!(open(&[limited], Rules).unwrap(), [0u16; 0]);
            assert_eq!(open(&[limited], Anywhere).unwrap(), [22]);
            assert_eq!(open(&[limited, "ufw allow 22/tcp"], Ask).unwrap(), [0u16; 0]);
        }
        for from in [Ask, Rules, Anywhere] {
            assert_eq!(open(&[], from).unwrap(), [22]);
            assert_eq!(open(&["ufw allow in on eth0 to any port 22"], from).unwrap(), [0u16; 0]);
        }
    }

    #[test]
    fn application_rules_count_for_the_ports_they_open() {
        let rules = lines(&["ufw allow 'Nginx Full'", "ufw deny 443/tcp"]);
        assert!(super::still_open(&rules, 443, "tcp", &Cards::default()).is_some());
        assert!(super::still_open(&rules, 443, "udp", &Cards::default()).is_none());
        assert!(super::still_open(&lines(&["ufw deny 443/tcp", "ufw allow 'Nginx Full'"]), 443, "tcp", &Cards::default()).is_none());
    }

    #[test]
    fn a_new_ssh_port_keeps_the_limits_of_the_old_one() {
        let plan = |rules: &[&str], active| {
            let p = super::plan_ssh_port(&lines(rules), active, 22, 2222).unwrap();
            (joined(&p.add), joined(&p.take_back), joined(&p.drop_old))
        };
        let (add, back, old) = plan(&["ufw allow 22/tcp comment 'ssh'"], true);
        assert_eq!(add, ["allow 2222/tcp comment ssh"]);
        assert_eq!(back, ["delete allow 2222/tcp"]);
        assert_eq!(old, ["delete allow 22/tcp"]);

        let (add, _, old) = plan(
            &[
                "ufw allow from 203.0.113.0/24 to any port 22 proto tcp",
                "ufw allow in on tailscale0 to any port 22",
                "ufw limit OpenSSH",
                "ufw allow from 198.51.100.7 to any app OpenSSH",
                "ufw allow 22,8022/tcp",
                "ufw deny from 192.0.2.1 to any port 22",
                "ufw allow 443/tcp",
            ],
            true,
        );
        assert_eq!(
            add,
            [
                "allow from 203.0.113.0/24 to any port 2222 proto tcp",
                "allow in on tailscale0 to any port 2222 proto tcp",
                "limit 2222/tcp",
                "allow from 198.51.100.7 to any port 2222 proto tcp",
                "allow 2222/tcp",
                "deny from 192.0.2.1 to any port 2222 proto tcp",
            ]
        );
        assert_eq!(
            old,
            [
                "delete allow from 203.0.113.0/24 to any port 22 proto tcp",
                "delete allow in on tailscale0 to any port 22",
                "delete limit OpenSSH",
                "delete allow from 198.51.100.7 to any app OpenSSH",
            ]
        );

        assert!(plan(&["ufw allow in on tailscale0"], true).0.is_empty());
        assert_eq!(plan(&[], false).0, ["allow 2222/tcp"]);
        let unknown = lines(&["ufw allow 'My SSH'"]);
        assert_eq!(super::plan_ssh_port(&unknown, true, 22, 2222).unwrap_err(), unknown[0]);
        assert!(super::plan_ssh_port(&unknown, false, 22, 2222).is_ok());
        assert!(super::plan_ssh_port(&unknown, true, 22, 8022).is_err());
        let opened = lines(&["ufw allow 'My SSH'", "ufw allow 2222/tcp"]);
        assert!(super::plan_ssh_port(&opened, true, 22, 2222).unwrap().add.is_empty());
        let (add, back, _) = plan(&["ufw allow 22/tcp", "ufw allow 2222/tcp comment 'mine'"], true);
        assert!(add.is_empty() && back.is_empty());
        let (add, back, _) = plan(&["ufw allow 22/tcp", "ufw deny 2222/tcp"], true);
        assert_eq!((add, back), (vec!["allow 2222/tcp".to_string()], vec!["deny 2222/tcp".to_string()]));
    }

    #[test]
    fn turning_the_firewall_on_opens_ssh_only_where_no_rule_does() {
        let lets = |rules: &[&str]| super::rule_for_ssh(&lines(rules), 22, &Cards::default()).is_some();
        for rule in [
            "ufw allow 22/tcp",
            "ufw limit 22",
            "ufw allow OpenSSH",
            "ufw allow from 203.0.113.0/24 to any port 22",
            "ufw allow in on tailscale0 to any port 22",
        ] {
            assert!(lets(&[rule]), "{rule}");
        }
        for rules in [
            &[][..],
            &["ufw allow in on tailscale0"],
            &["ufw allow in on docker0 to any port 22"],
            &["ufw deny 22/tcp"],
            &["ufw allow 443/tcp"],
        ] {
            assert!(!lets(rules), "{rules:?}");
        }
    }
}
