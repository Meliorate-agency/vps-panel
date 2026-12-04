use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::handlers::dns::{
    is_valid_zone, normalize_zone, ns_pair_for, own_addrs, pdns_conn, zone_ns,
};
use crate::handlers::mail_check::{join_names, parse_soa_short, Dig, Lookup, Resolver};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    Json,
};
use mysql_async::prelude::*;
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const CHECK_DEADLINE: Duration = Duration::from_secs(22);
const DIG_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_HOSTS: usize = 4;
const MAX_ADDRESSES: usize = 2;
const MAX_PARENT_SERVERS: usize = 3;
const NO_DIG: &str = "dig is not installed on this server (apt install bind9-dnsutils).";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum RegistryView {
    Listed { ns: Vec<String> },
    Unreadable { error: String },
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct PublicView {
    pub ns: Vec<String>,
    pub soa_mname: Option<String>,
    pub serial: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NsAnswer {
    pub host: String,
    pub addresses: Vec<String>,
    pub answers: bool,
    pub serial: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PublicCheck {
    pub domain: String,
    pub expected_ns: Vec<String>,
    pub hosted_here: bool,
    pub registry: RegistryView,
    pub public: PublicView,
    pub nameservers: Vec<NsAnswer>,
    pub delegated_here: bool,
    pub serial_matches: bool,
    pub status: &'static str,
    pub notes: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Verdict {
    pub status: &'static str,
    pub delegated_here: bool,
    pub serial_matches: bool,
    pub notes: Vec<String>,
}

pub async fn public_check(
    State(state): State<AppState>,
    Path(domain): Path<String>,
) -> AgentResult<Json<PublicCheck>> {
    let domain = normalize_zone(&domain);
    if !is_valid_zone(&domain) {
        return Err(AgentError::Invalid("invalid domain name".into()));
    }
    let (ns1, ns2) = ns_pair_for(&domain, &state.panel_db);
    let expected = vec![ns1, ns2];
    let work = async {
        tokio::join!(
            zone_ns(&state, &domain),
            local_serial(&state, &domain),
            gather(&state, &domain),
        )
    };
    let (hosted_here, local, registry, public, nameservers) =
        match tokio::time::timeout(CHECK_DEADLINE, work).await {
            Ok((served, local, (registry, public, nameservers))) => {
                (served.is_some(), local, registry, public, nameservers)
            }
            Err(_) => (
                zone_ns(&state, &domain).await.is_some(),
                None,
                RegistryView::Unreadable {
                    error: "The check took too long and was stopped. Try again in a minute.".into(),
                },
                PublicView::default(),
                Vec::new(),
            ),
        };
    let verdict = judge(
        &domain,
        &expected,
        hosted_here,
        local,
        &registry,
        &public,
        &nameservers,
    );
    Ok(Json(PublicCheck {
        domain,
        expected_ns: expected,
        hosted_here,
        registry,
        public,
        nameservers,
        delegated_here: verdict.delegated_here,
        serial_matches: verdict.serial_matches,
        status: verdict.status,
        notes: verdict.notes,
    }))
}

async fn local_serial(state: &AppState, domain: &str) -> Option<u64> {
    let mut conn = pdns_conn(state).await.ok()?;
    let content: Option<String> = conn
        .exec_first(
            "SELECT r.content FROM records r JOIN domains d ON d.id = r.domain_id \
             WHERE d.name = ? AND r.name = ? AND r.type = 'SOA' LIMIT 1",
            (domain, domain),
        )
        .await
        .ok()?;
    parse_soa_short(&content?).map(|(_, serial)| serial)
}

async fn gather(state: &AppState, domain: &str) -> (RegistryView, PublicView, Vec<NsAnswer>) {
    let dig = Dig::default();
    let (registry, public, own) = tokio::join!(
        registry_view(&dig, domain),
        public_view(&dig, domain),
        own_addresses(state),
    );
    let hosts: Vec<String> = match &registry {
        RegistryView::Listed { ns } if !ns.is_empty() => ns.clone(),
        _ => public.ns.clone(),
    };
    let asks = hosts
        .iter()
        .take(MAX_HOSTS)
        .map(|host| ask_name_server(&dig, host, domain, &own));
    let nameservers = futures::future::join_all(asks).await;
    (registry, public, nameservers)
}

async fn own_addresses(state: &AppState) -> Vec<IpAddr> {
    let own = own_addrs(state).await;
    own.own_v4
        .iter()
        .chain(own.own_v6.iter())
        .filter_map(|a| a.parse::<IpAddr>().ok())
        .collect()
}

pub(crate) fn parents(domain: &str) -> Vec<String> {
    let labels: Vec<&str> = domain.split('.').collect();
    (1..labels.len()).map(|i| labels[i..].join(".")).collect()
}

async fn registry_view(dig: &Dig, domain: &str) -> RegistryView {
    let mut servers: Vec<String> = Vec::new();
    for parent in parents(domain) {
        match dig.lookup(&parent, "NS").await {
            Lookup::Records(hosts) => {
                servers = hosts;
                break;
            }
            Lookup::Empty => continue,
            Lookup::Failed(why) => {
                return RegistryView::Unreadable {
                    error: format!(
                        "The registry could not be asked: {}.",
                        why.trim_end_matches('.')
                    ),
                };
            }
        }
    }
    if servers.is_empty() {
        return RegistryView::Unreadable {
            error: format!("No registry name servers were found above {domain}."),
        };
    }
    let mut error = "The registry's name servers did not answer.".to_string();
    let mut asked = 0;
    for host in servers.iter().filter(|h| is_valid_zone(h)) {
        if asked >= MAX_PARENT_SERVERS {
            break;
        }
        let Lookup::Records(addrs) = dig.lookup(host, "A").await else {
            continue;
        };
        let Some(addr) = addrs
            .into_iter()
            .find(|a| a.parse::<IpAddr>().is_ok_and(is_public))
        else {
            continue;
        };
        asked += 1;
        match ask_parent(&addr, domain).await {
            Ok(ns) => return RegistryView::Listed { ns },
            Err(why) => error = why,
        }
    }
    RegistryView::Unreadable { error }
}

async fn ask_parent(addr: &str, domain: &str) -> Result<Vec<String>, String> {
    let at = format!("@{addr}");
    let run = exec::run(
        "dig",
        [
            "+norecurse",
            "+noall",
            "+authority",
            "+answer",
            "+time=2",
            "+tries=1",
            at.as_str(),
            domain,
            "NS",
        ],
    );
    match tokio::time::timeout(DIG_TIMEOUT, run).await {
        Ok(Ok(out)) => Ok(parse_authority_ns(&out.stdout, domain)),
        Ok(Err(AgentError::Io(e))) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(NO_DIG.to_string())
        }
        _ => Err("The registry's name servers did not answer.".to_string()),
    }
}

async fn public_view(dig: &Dig, domain: &str) -> PublicView {
    let (ns, soa) = tokio::join!(dig.lookup(domain, "NS"), dig.lookup(domain, "SOA"));
    let mut view = PublicView::default();
    match ns {
        Lookup::Records(hosts) => view.ns = hosts,
        Lookup::Empty => {}
        Lookup::Failed(why) => {
            view.error = Some(format!(
                "Public resolvers could not be asked: {}.",
                why.trim_end_matches('.')
            ));
        }
    }
    if let Lookup::Records(fields) = soa {
        view.soa_mname = fields.first().cloned();
        view.serial = fields.get(1).and_then(|s| s.parse().ok());
    }
    view
}

async fn ask_name_server<R: Resolver>(
    dig: &R,
    host: &str,
    domain: &str,
    own: &[IpAddr],
) -> NsAnswer {
    if !is_valid_zone(host) {
        return NsAnswer {
            host: host.to_string(),
            addresses: Vec::new(),
            answers: false,
            serial: None,
            note: Some(format!(
                "{host} is not a valid host name, so it was not asked."
            )),
        };
    }
    let (a, aaaa) = tokio::join!(dig.lookup(host, "A"), dig.lookup(host, "AAAA"));
    let mut addresses: Vec<String> = Vec::new();
    for lookup in [a, aaaa] {
        if let Lookup::Records(found) = lookup {
            if let Some(first) = found.into_iter().next() {
                addresses.push(first);
            }
        }
    }
    addresses.truncate(MAX_ADDRESSES);
    let mut answer = NsAnswer {
        host: host.to_string(),
        addresses: addresses.clone(),
        answers: false,
        serial: None,
        note: None,
    };
    if addresses.is_empty() {
        answer.note = Some(format!("{host} has no address in public DNS."));
        return answer;
    }
    let mut skipped = false;
    for addr in &addresses {
        let Ok(ip) = addr.parse::<IpAddr>() else {
            continue;
        };
        if !may_ask(ip, own) {
            skipped = true;
            continue;
        }
        if let Some(serial) = ask_soa(addr, domain).await {
            answer.answers = true;
            answer.serial = answer.serial.or(Some(serial));
        }
    }
    if !answer.answers {
        answer.note = Some(if skipped {
            format!("{host} points at an address that is not public, so it was not asked.")
        } else {
            format!("{host} did not answer for {domain}.")
        });
    }
    answer
}

async fn ask_soa(addr: &str, domain: &str) -> Option<u64> {
    let at = format!("@{addr}");
    let run = exec::run(
        "dig",
        [
            "+short",
            "+norecurse",
            "+time=2",
            "+tries=1",
            at.as_str(),
            domain,
            "SOA",
        ],
    );
    let out = tokio::time::timeout(DIG_TIMEOUT, run).await.ok()?.ok()?;
    out.stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .find_map(parse_soa_short)
        .map(|(_, serial)| serial)
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    !crate::server_ip::is_private_v4(&ip) && ip.octets()[0] < 224
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xe000) == 0x2000
}

pub(crate) fn may_ask(ip: IpAddr, own: &[IpAddr]) -> bool {
    own.contains(&ip) || is_public(ip)
}

fn host_name(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

pub(crate) fn parse_authority_ns(text: &str, domain: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5
            || !fields[2].eq_ignore_ascii_case("IN")
            || !fields[3].eq_ignore_ascii_case("NS")
            || host_name(fields[0]) != domain
        {
            continue;
        }
        let host = host_name(fields[4]);
        if !host.is_empty() && !out.contains(&host) {
            out.push(host);
        }
    }
    out
}

fn same_names(a: &[String], b: &[String]) -> bool {
    let norm = |v: &[String]| {
        let mut v: Vec<String> = v.iter().map(|s| host_name(s)).collect();
        v.sort();
        v.dedup();
        v
    };
    norm(a) == norm(b)
}

pub(crate) fn judge(
    domain: &str,
    expected: &[String],
    hosted_here: bool,
    local_serial: Option<u64>,
    registry: &RegistryView,
    public: &PublicView,
    nameservers: &[NsAnswer],
) -> Verdict {
    let mut notes: Vec<String> = Vec::new();
    let ours = join_names(expected);
    let registry_ns = match registry {
        RegistryView::Listed { ns } => Some(ns.as_slice()),
        RegistryView::Unreadable { .. } => None,
    };
    let delegated_here = registry_ns.is_some_and(|ns| !ns.is_empty() && same_names(ns, expected));
    let answering: Vec<&NsAnswer> = nameservers.iter().filter(|n| n.answers).collect();
    let serial_matches = hosted_here
        && local_serial.is_some()
        && !answering.is_empty()
        && answering.iter().all(|n| n.serial == local_serial);

    let view: Option<&[String]> = match (registry, registry_ns) {
        (_, Some(ns)) if !ns.is_empty() => Some(ns),
        (_, Some(_)) => None,
        (RegistryView::Unreadable { error }, None) => {
            notes.push(error.clone());
            if public.ns.is_empty() {
                None
            } else {
                notes.push("This goes by what public resolvers report instead.".to_string());
                Some(public.ns.as_slice())
            }
        }
        (RegistryView::Listed { .. }, None) => None,
    };

    let status = match view {
        None => {
            if registry_ns.is_some() {
                notes.push(format!(
                    "The registry lists no name servers for {domain}. It may not be registered, or its registration may have lapsed."
                ));
            } else if let Some(error) = &public.error {
                notes.push(error.clone());
            } else {
                notes.push(format!(
                    "Public resolvers show no name servers for {domain} either."
                ));
            }
            "failed"
        }
        Some(ns) if !same_names(ns, expected) => {
            let source = if registry_ns.is_some() {
                "The registry lists"
            } else {
                "Public resolvers show"
            };
            notes.push(format!(
                "{source} {}, not this server's names {ours}. Set the name servers to {ours} at the registrar.",
                join_names(ns)
            ));
            "elsewhere"
        }
        Some(ns) => {
            if registry_ns.is_some() {
                notes.push(format!(
                    "The registry lists {}, this server's names.",
                    join_names(ns)
                ));
            }
            if !hosted_here {
                notes.push(format!(
                    "{domain} is not hosted on this server, so its name servers have nothing to answer. Add it on the Domains page."
                ));
                "failed"
            } else if answering.is_empty() {
                notes.extend(nameservers.iter().filter_map(|n| n.note.clone()));
                notes.push(format!(
                    "None of the name servers answered for {domain}. Check that each name has a child name server at the registrar pointing at this server."
                ));
                "failed"
            } else {
                notes.extend(
                    nameservers
                        .iter()
                        .filter(|n| !n.answers)
                        .filter_map(|n| n.note.clone()),
                );
                if let Some(error) = &public.error {
                    notes.push(error.clone());
                    "ok"
                } else if public.ns.is_empty() {
                    notes.push(
                        "Public resolvers do not show its name servers yet; that clears within 48 hours.".to_string(),
                    );
                    "pending"
                } else if !same_names(&public.ns, expected) {
                    notes.push(format!(
                        "Public resolvers still show {}; that clears within 48 hours.",
                        join_names(&public.ns)
                    ));
                    "pending"
                } else {
                    "ok"
                }
            }
        }
    };

    if hosted_here {
        if let Some(local) = local_serial {
            for n in &answering {
                if let Some(serial) = n.serial.filter(|s| *s != local) {
                    notes.push(format!(
                        "{} answers with serial {serial}, but this server's copy of {domain} has serial {local}. If {} is not this server, its address is wrong.",
                        n.host, n.host
                    ));
                }
            }
        }
    }

    Verdict {
        status,
        delegated_here,
        serial_matches,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "example.com";
    const SERIAL: u64 = 2026120301;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn expected() -> Vec<String> {
        names(&["ns1.example.com", "ns2.example.com"])
    }

    fn listed(items: &[&str]) -> RegistryView {
        RegistryView::Listed { ns: names(items) }
    }

    fn public(items: &[&str]) -> PublicView {
        PublicView {
            ns: names(items),
            soa_mname: items.first().map(|s| s.to_string()),
            serial: Some(SERIAL),
            error: None,
        }
    }

    fn answer(host: &str, serial: Option<u64>) -> NsAnswer {
        NsAnswer {
            host: host.to_string(),
            addresses: names(&["203.0.113.10"]),
            answers: serial.is_some(),
            serial,
            note: serial
                .is_none()
                .then(|| format!("{host} did not answer for {DOMAIN}.")),
        }
    }

    fn both_answer() -> Vec<NsAnswer> {
        vec![
            answer("ns1.example.com", Some(SERIAL)),
            answer("ns2.example.com", Some(SERIAL)),
        ]
    }

    #[test]
    fn the_authority_section_gives_the_delegated_name_servers() {
        let text = "\
example.com.\t\t172800\tIN\tNS\tNS1.Example.com.
example.com.\t\t172800\tIN\tNS\tns2.example.com.
example.com.\t\t172800\tIN\tNS\tns2.example.com.
other.com.\t\t172800\tIN\tNS\tns1.other.com.
com.\t\t900\tIN\tSOA\ta.gtld-servers.net. nstld.verisign-grs.com. 1 2 3 4 5
;; communications error to 192.0.2.1#53: timed out
";
        assert_eq!(parse_authority_ns(text, DOMAIN), expected());
        assert!(parse_authority_ns("", DOMAIN).is_empty());
    }

    struct Recorder(std::sync::Mutex<Vec<String>>);

    impl Resolver for Recorder {
        fn lookup<'a>(
            &'a self,
            name: &'a str,
            rtype: &'a str,
        ) -> crate::handlers::mail_check::BoxFut<'a, Lookup> {
            self.0.lock().unwrap().push(format!("{name} {rtype}"));
            Box::pin(async { Lookup::Empty })
        }
    }

    #[tokio::test]
    async fn a_name_server_name_that_could_pass_as_an_option_is_never_looked_up() {
        let dig = Recorder(std::sync::Mutex::new(Vec::new()));
        for host in [
            "-f/etc/shadow",
            "-x",
            "+tcp",
            "ns1 .example.com",
            "ns1.example.com;id",
            "@1.2.3.4",
        ] {
            let answer = ask_name_server(&dig, host, DOMAIN, &[]).await;
            assert!(!answer.answers);
            assert!(answer.addresses.is_empty());
            assert_eq!(
                answer.note.as_deref(),
                Some(format!("{host} is not a valid host name, so it was not asked.").as_str())
            );
        }
        assert!(dig.0.lock().unwrap().is_empty());
        ask_name_server(&dig, "ns1.example.com", DOMAIN, &[]).await;
        assert_eq!(
            *dig.0.lock().unwrap(),
            vec![
                "ns1.example.com A".to_string(),
                "ns1.example.com AAAA".to_string()
            ]
        );
    }

    #[test]
    fn the_registry_is_looked_for_above_the_domain() {
        assert_eq!(parents("example.com"), names(&["com"]));
        assert_eq!(
            parents("shop.example.co.uk"),
            names(&["example.co.uk", "co.uk", "uk"])
        );
    }

    #[test]
    fn only_public_addresses_and_this_servers_own_are_asked() {
        let own: Vec<IpAddr> = vec!["10.0.0.5".parse().unwrap()];
        assert!(may_ask("203.0.113.10".parse().unwrap(), &own));
        assert!(may_ask("2a01:4f8::1".parse().unwrap(), &own));
        assert!(may_ask("10.0.0.5".parse().unwrap(), &own));
        for addr in [
            "10.0.0.6",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "224.0.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.6",
        ] {
            assert!(
                !may_ask(addr.parse().unwrap(), &own),
                "{addr} must not be asked"
            );
        }
    }

    #[test]
    fn a_domain_delegated_here_that_answers_is_ok() {
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&["ns2.example.com", "ns1.example.com"]),
            &public(&["ns1.example.com", "ns2.example.com"]),
            &both_answer(),
        );
        assert_eq!(v.status, "ok");
        assert!(v.delegated_here);
        assert!(v.serial_matches);
        assert_eq!(
            v.notes,
            vec![
                "The registry lists ns2.example.com, ns1.example.com, this server's names."
                    .to_string()
            ]
        );
    }

    #[test]
    fn resolvers_with_the_old_name_servers_are_pending() {
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&["ns1.example.com", "ns2.example.com"]),
            &public(&["dns1.registrar-servers.com", "dns2.registrar-servers.com"]),
            &both_answer(),
        );
        assert_eq!(v.status, "pending");
        assert!(v.delegated_here);
        assert_eq!(
            v.notes.last().unwrap(),
            "Public resolvers still show dns1.registrar-servers.com, dns2.registrar-servers.com; that clears within 48 hours."
        );
    }

    #[test]
    fn a_registry_with_other_name_servers_is_elsewhere() {
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&["dns1.registrar-servers.com", "dns2.registrar-servers.com"]),
            &public(&["dns1.registrar-servers.com", "dns2.registrar-servers.com"]),
            &[],
        );
        assert_eq!(v.status, "elsewhere");
        assert!(!v.delegated_here);
        assert!(!v.serial_matches);
        assert_eq!(
            v.notes,
            vec!["The registry lists dns1.registrar-servers.com, dns2.registrar-servers.com, not this server's names ns1.example.com, ns2.example.com. Set the name servers to ns1.example.com, ns2.example.com at the registrar.".to_string()]
        );
    }

    #[test]
    fn name_servers_that_do_not_answer_fail() {
        let none = vec![
            answer("ns1.example.com", None),
            answer("ns2.example.com", None),
        ];
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&["ns1.example.com", "ns2.example.com"]),
            &public(&[]),
            &none,
        );
        assert_eq!(v.status, "failed");
        assert!(v.delegated_here);
        assert!(!v.serial_matches);
        assert!(v
            .notes
            .iter()
            .any(|n| n == "ns1.example.com did not answer for example.com."));
        assert!(v
            .notes
            .last()
            .unwrap()
            .starts_with("None of the name servers answered"));
    }

    #[test]
    fn a_domain_sent_here_but_not_hosted_fails() {
        let v = judge(
            DOMAIN,
            &expected(),
            false,
            None,
            &listed(&["ns1.example.com", "ns2.example.com"]),
            &public(&["ns1.example.com", "ns2.example.com"]),
            &[],
        );
        assert_eq!(v.status, "failed");
        assert!(v.delegated_here);
        assert!(!v.serial_matches);
        assert!(v
            .notes
            .last()
            .unwrap()
            .starts_with("example.com is not hosted on this server"));
    }

    #[test]
    fn a_registry_without_name_servers_fails() {
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&[]),
            &public(&[]),
            &[],
        );
        assert_eq!(v.status, "failed");
        assert!(!v.delegated_here);
        assert!(v.notes[0].starts_with("The registry lists no name servers for example.com."));
    }

    #[test]
    fn an_unreadable_registry_falls_back_to_public_resolvers() {
        let registry = RegistryView::Unreadable {
            error: "The registry's name servers did not answer.".into(),
        };
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &registry,
            &public(&["ns1.example.com", "ns2.example.com"]),
            &both_answer(),
        );
        assert_eq!(v.status, "ok");
        assert!(!v.delegated_here);
        assert_eq!(v.notes[0], "The registry's name servers did not answer.");
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &registry,
            &PublicView::default(),
            &[],
        );
        assert_eq!(v.status, "failed");
    }

    #[test]
    fn a_name_server_with_another_serial_is_pointed_out() {
        let answers = vec![
            answer("ns1.example.com", Some(SERIAL)),
            answer("ns2.example.com", Some(7)),
        ];
        let v = judge(
            DOMAIN,
            &expected(),
            true,
            Some(SERIAL),
            &listed(&["ns1.example.com", "ns2.example.com"]),
            &public(&["ns1.example.com", "ns2.example.com"]),
            &answers,
        );
        assert_eq!(v.status, "ok");
        assert!(!v.serial_matches);
        assert_eq!(
            v.notes.last().unwrap(),
            "ns2.example.com answers with serial 7, but this server's copy of example.com has serial 2026120301. If ns2.example.com is not this server, its address is wrong."
        );
    }

    #[test]
    fn the_answer_has_the_documented_shape() {
        let check = PublicCheck {
            domain: DOMAIN.into(),
            expected_ns: expected(),
            hosted_here: true,
            registry: RegistryView::Unreadable { error: "x".into() },
            public: PublicView::default(),
            nameservers: vec![],
            delegated_here: false,
            serial_matches: false,
            status: "failed",
            notes: vec![],
        };
        let json = serde_json::to_value(&check).unwrap();
        assert_eq!(json["registry"], serde_json::json!({ "error": "x" }));
        assert_eq!(
            json["public"],
            serde_json::json!({ "ns": [], "soa_mname": null, "serial": null })
        );
        let listed = serde_json::to_value(listed(&["ns1.example.com"])).unwrap();
        assert_eq!(listed, serde_json::json!({ "ns": ["ns1.example.com"] }));
    }
}
