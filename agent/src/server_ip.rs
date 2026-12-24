use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tokio::net::lookup_host;

pub fn parse_ipv4(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => Some(v4.to_string()),
        _ => None,
    }
}

pub fn parse_ipv6(s: &str) -> Option<String> {
    let trimmed = s.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => Some(v6.to_string()),
        _ => None,
    }
}

pub async fn resolve_ipv4(caller_supplied: Option<&str>, panel_host: &str) -> Option<String> {
    if let Some(ip) = caller_supplied
        .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local())
    {
        return Some(ip.to_string());
    }
    ipv4_facts(panel_host).await.address()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ipv4Facts {
    pub host: String,
    pub named: Vec<String>,
    pub interfaces: Vec<(String, String)>,
    pub default_source: Option<String>,
}

pub(crate) fn is_public_v4(ip: &str) -> bool {
    ip.parse::<Ipv4Addr>().is_ok_and(|ip| !is_private_v4(&ip))
}

impl Ipv4Facts {
    pub fn on_interface(&self, ip: &str) -> bool {
        self.interfaces.iter().any(|(_, a)| a == ip)
    }

    pub fn device_of(&self, ip: &str) -> Option<&str> {
        self.interfaces
            .iter()
            .find(|(_, a)| a == ip)
            .map(|(dev, _)| dev.as_str())
    }

    pub fn own_public(&self) -> Option<&str> {
        self.default_source
            .as_deref()
            .filter(|s| is_public_v4(s) && self.on_interface(s))
            .or_else(|| {
                self.interfaces
                    .iter()
                    .map(|(_, a)| a.as_str())
                    .find(|a| is_public_v4(a))
            })
    }

    pub fn address(&self) -> Option<String> {
        if let Some(mine) = self
            .named
            .iter()
            .find(|a| is_public_v4(a) && self.on_interface(a))
        {
            return Some(mine.clone());
        }
        match (self.own_public(), self.named.first()) {
            (Some(own), _) => Some(own.to_string()),
            (None, named) => named.filter(|a| is_public_v4(a)).cloned(),
        }
    }

    pub fn connected(&self) -> bool {
        self.own_public().is_some() || self.default_source.is_some()
    }

    pub fn foreign(&self) -> Option<&str> {
        if self.named.iter().any(|a| self.on_interface(a)) {
            return None;
        }
        self.own_public()?;
        self.named.first().map(String::as_str)
    }

    pub fn reaching(&self) -> Vec<String> {
        let mut own: Vec<String> = Vec::new();
        let all = self
            .address()
            .into_iter()
            .chain(self.interfaces.iter().map(|(_, a)| a.clone()))
            .chain(self.named.iter().cloned());
        for ip in all {
            if !own.contains(&ip) {
                own.push(ip);
            }
        }
        own
    }
}

pub async fn ipv4_facts(config_host: &str) -> Ipv4Facts {
    let host = panel_host_now(config_host).await;
    let named = match parse_ipv4(&host) {
        Some(ip) => vec![ip],
        None => named_ipv4s(&host).await,
    };
    Ipv4Facts {
        host,
        named,
        interfaces: ipv4_devices().await,
        default_source: default_source_ipv4().await,
    }
}

async fn named_ipv4s(host: &str) -> Vec<String> {
    let limit = std::time::Duration::from_secs(5);
    let named = tokio::time::timeout(limit, lookup_host(format!("{host}:0")))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|addrs| public_ipv4s(addrs.map(|a| a.ip())))
        .unwrap_or_default();
    if !named.is_empty() || !host.contains('.') {
        return named;
    }
    tokio::time::timeout(limit, public_dns_ipv4s(host))
        .await
        .unwrap_or_default()
}

async fn public_dns_ipv4s(host: &str) -> Vec<String> {
    for resolver in ["@1.1.1.1", "@8.8.8.8", "@9.9.9.9"] {
        let args = ["+short", "+time=1", "+tries=1", resolver, host, "A"];
        if let Ok(out) = crate::exec::run("dig", args).await {
            return parse_dig_ipv4s(&out.stdout);
        }
    }
    Vec::new()
}

fn parse_dig_ipv4s(output: &str) -> Vec<String> {
    public_ipv4s(output.lines().filter_map(|l| l.trim().parse::<IpAddr>().ok()))
}

pub async fn resolve_ipv6(caller_supplied: Option<&str>, panel_host: &str) -> Option<String> {
    if let Some(ip) = caller_supplied
        .and_then(|s| s.trim().trim_start_matches('[').trim_end_matches(']').parse::<Ipv6Addr>().ok())
        .filter(usable_ipv6)
    {
        return Some(ip.to_string());
    }
    if let Some(ip) = parse_ipv6(panel_host) {
        return Some(ip);
    }
    match lookup_host(format!("{panel_host}:0")).await {
        Ok(iter) => iter
            .filter_map(|addr| match addr.ip() {
                IpAddr::V6(v6) if usable_ipv6(&v6) => Some(v6.to_string()),
                _ => None,
            })
            .next(),
        Err(_) => None,
    }
}

fn usable_ipv6(ip: &Ipv6Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && (ip.segments()[0] & 0xffc0) != 0xfe80
}

pub async fn panel_host_now(config_host: &str) -> String {
    let live = crate::handlers::system::current_panel_host().await;
    if live.is_empty() {
        config_host.to_string()
    } else {
        live
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ipv6Source {
    Setting,
    Hostname,
    Interface,
    None,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ipv6Facts {
    pub host: String,
    pub published: Option<String>,
    pub on_interfaces: Vec<String>,
    pub setting: String,
}

impl Ipv6Facts {
    pub fn usable(&self) -> Option<String> {
        self.published
            .as_ref()
            .filter(|p| self.on_interfaces.contains(p))
            .cloned()
    }

    pub fn chosen(&self) -> Option<String> {
        parse_ipv6(&self.setting)
    }

    pub fn in_effect(&self) -> (Option<String>, Ipv6Source) {
        if let Some(chosen) = self.chosen() {
            return if self.on_interfaces.contains(&chosen) {
                (Some(chosen), Ipv6Source::Setting)
            } else {
                (None, Ipv6Source::None)
            };
        }
        if let Some(named) = self.usable() {
            return (Some(named), Ipv6Source::Hostname);
        }
        let mut public = self.on_interfaces.iter().filter(|a| !is_ula(a));
        match (public.next(), public.next()) {
            (Some(only), None) => (Some(only.clone()), Ipv6Source::Interface),
            _ => (None, Ipv6Source::None),
        }
    }

    pub fn address(&self) -> Option<String> {
        self.in_effect().0
    }

    pub fn own(&self) -> Vec<String> {
        let mut own = self.on_interfaces.clone();
        if let Some(chosen) = self.chosen() {
            if !own.contains(&chosen) {
                own.push(chosen);
            }
        }
        own
    }
}

pub fn is_ula(addr: &str) -> bool {
    addr.parse::<Ipv6Addr>()
        .is_ok_and(|ip| (ip.segments()[0] & 0xfe00) == 0xfc00)
}

pub fn ipv6_setting(panel_db: &crate::db::PanelDb) -> String {
    panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'ipv6.address'",
                [],
                |row| row.get::<_, String>(0),
            )
        })
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

pub fn ipv6_new_domains(panel_db: &crate::db::PanelDb) -> bool {
    panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'ipv6.new_domains'",
                [],
                |row| row.get::<_, String>(0),
            )
        })
        .is_ok_and(|v| v.trim() == "on")
}

pub async fn ipv6_facts(panel_db: &crate::db::PanelDb, config_host: &str) -> Ipv6Facts {
    let host = panel_host_now(config_host).await;
    let published = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        resolve_ipv6(None, &host),
    )
    .await
    .unwrap_or(None);
    Ipv6Facts {
        host,
        published,
        on_interfaces: ipv6s_on_interfaces().await,
        setting: ipv6_setting(panel_db),
    }
}

pub async fn server_ipv6(panel_db: &crate::db::PanelDb, config_host: &str) -> Option<String> {
    ipv6_facts(panel_db, config_host).await.address()
}

pub async fn read_ipv6s_on_interfaces() -> Option<Vec<String>> {
    let out = crate::exec::run("ip", ["-6", "-o", "addr", "show", "scope", "global"])
        .await
        .ok()?;
    Some(
        parse_interface_ipv6_devices(&out.stdout)
            .into_iter()
            .map(|(_, ip)| ip)
            .collect(),
    )
}

pub async fn ipv6s_on_interfaces() -> Vec<String> {
    ipv6_devices().await.into_iter().map(|(_, ip)| ip).collect()
}

pub async fn ipv6_devices() -> Vec<(String, String)> {
    match crate::exec::run("ip", ["-6", "-o", "addr", "show", "scope", "global"]).await {
        Ok(out) => parse_interface_ipv6_devices(&out.stdout),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
fn parse_interface_ipv6s(ip_output: &str) -> Vec<String> {
    parse_interface_ipv6_devices(ip_output)
        .into_iter()
        .map(|(_, ip)| ip)
        .collect()
}

fn parse_interface_ipv6_devices(ip_output: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in ip_output.lines() {
        let mut it = line.split_whitespace();
        let Some(dev) = it.nth(1).filter(|dev| *dev != "lo") else {
            continue;
        };
        let mut it = it.skip_while(|t| *t != "inet6");
        let Some(ip) = it
            .nth(1)
            .and_then(|cidr| cidr.split('/').next())
            .and_then(|s| s.parse::<Ipv6Addr>().ok())
            .filter(usable_ipv6)
        else {
            continue;
        };
        let transient = it
            .take_while(|t| !t.starts_with('\\'))
            .any(|flag| matches!(flag, "tentative" | "dadfailed" | "temporary" | "deprecated"));
        let ip = ip.to_string();
        if !transient && !out.iter().any(|(_, a)| *a == ip) {
            out.push((dev.to_string(), ip));
        }
    }
    out
}

pub(crate) async fn ipv4_devices() -> Vec<(String, String)> {
    match crate::exec::run("ip", ["-4", "-o", "addr", "show", "scope", "global"]).await {
        Ok(out) => parse_interface_ipv4s(&out.stdout),
        Err(_) => Vec::new(),
    }
}

fn is_docker_device(dev: &str) -> bool {
    let dev = dev.split('@').next().unwrap_or(dev);
    let docker_network = dev
        .strip_prefix("br-")
        .is_some_and(|id| id.len() == 12 && id.chars().all(|c| c.is_ascii_hexdigit()));
    matches!(dev, "docker0" | "docker_gwbridge") || dev.starts_with("veth") || docker_network
}

fn parse_interface_ipv4s(ip_output: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in ip_output.lines() {
        let mut it = line.split_whitespace();
        let Some(dev) = it
            .nth(1)
            .filter(|dev| *dev != "lo" && !is_docker_device(dev))
        else {
            continue;
        };
        if let Some(ip) = it
            .skip_while(|t| *t != "inet")
            .nth(1)
            .and_then(|cidr| cidr.split('/').next())
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
        {
            let ip = ip.to_string();
            if !out.iter().any(|(_, a)| *a == ip) {
                out.push((dev.to_string(), ip));
            }
        }
    }
    out
}

fn route_field(output: &str, key: &str) -> Option<String> {
    let mut it = output.split_whitespace().skip_while(|t| *t != key);
    it.nth(1).map(str::to_string)
}

pub async fn default_source_ipv4() -> Option<String> {
    let out = crate::exec::run("ip", ["-4", "route", "get", "1.1.1.1"])
        .await
        .ok()?;
    route_field(&out.stdout, "src").and_then(|s| parse_ipv4(&s))
}

pub async fn has_no_ipv4_route() -> bool {
    match crate::exec::run("ip", ["-4", "route", "get", "1.1.1.1"]).await {
        Ok(_) => false,
        Err(e) => says_no_route(&e.to_string()),
    }
}

fn says_no_route(error: &str) -> bool {
    error.contains("unreachable")
}

pub async fn route_dev_from(addr: &str) -> Option<String> {
    let addr = parse_ipv4(addr)?;
    let out = crate::exec::run("ip", ["-4", "route", "get", "1.1.1.1", "from", addr.as_str()])
        .await
        .ok()?;
    route_field(&out.stdout, "dev")
}

pub fn is_private_v4(ip: &Ipv4Addr) -> bool {
    let oct = ip.octets();
    matches!(oct[0], 0 | 10 | 127)
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
        || (oct[0] == 192 && oct[1] == 168)
        || (oct[0] == 169 && oct[1] == 254)
        || (oct[0] == 100 && (64..=127).contains(&oct[1]))
}

fn public_ipv4s(addrs: impl Iterator<Item = IpAddr>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for addr in addrs {
        if let IpAddr::V4(v4) = addr {
            let ip = v4.to_string();
            if !is_private_v4(&v4) && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

pub async fn ipv4_on_interfaces() -> Option<String> {
    let out = crate::exec::run("ip", ["-4", "-o", "addr", "show", "scope", "global"])
        .await
        .ok()?;
    pick_interface_ipv4(&out.stdout)
}

fn pick_interface_ipv4(ip_output: &str) -> Option<String> {
    let addrs = parse_interface_ipv4s(ip_output);
    addrs
        .iter()
        .find(|(_, ip)| is_public_v4(ip))
        .or(addrs.first())
        .map(|(_, ip)| ip.clone())
}

#[cfg(test)]
mod tests {
    use super::{
        is_docker_device, is_ula, parse_dig_ipv4s, parse_interface_ipv4s,
        parse_interface_ipv6_devices, parse_interface_ipv6s, pick_interface_ipv4, public_ipv4s,
        resolve_ipv4, resolve_ipv6, route_field, says_no_route, Ipv4Facts, Ipv6Facts,
    };
    use std::net::IpAddr;

    fn v4(named: &[&str], interfaces: &[(&str, &str)]) -> Ipv4Facts {
        Ipv4Facts {
            host: "panel.example.com".into(),
            named: named.iter().map(|s| s.to_string()).collect(),
            interfaces: interfaces
                .iter()
                .map(|(dev, ip)| (dev.to_string(), ip.to_string()))
                .collect(),
            default_source: interfaces.first().map(|(_, ip)| ip.to_string()),
        }
    }

    #[test]
    fn the_hostnames_address_is_this_servers_when_it_is_public_and_on_an_interface_owner_2026_12_23() {
        let f = v4(&["198.51.100.127"], &[("eth0", "198.51.100.127")]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        assert_eq!(f.foreign(), None);
        let f = v4(
            &["203.0.113.9"],
            &[("eth0", "198.51.100.127"), ("eth0", "203.0.113.9")],
        );
        assert_eq!(f.address().as_deref(), Some("203.0.113.9"));
        assert_eq!(f.foreign(), None);
        let f = v4(&["192.0.2.50", "198.51.100.127"], &[("eth0", "198.51.100.127")]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        assert_eq!(f.foreign(), None);
        let f = v4(&["192.168.1.10"], &[("eth0", "192.168.1.10")]);
        assert_eq!(f.address(), None);
        assert_eq!(f.reaching(), vec!["192.168.1.10"]);
    }

    #[test]
    fn a_hostname_pointing_elsewhere_does_not_name_a_server_with_a_public_address() {
        let f = v4(&["104.16.1.1"], &[("eth0", "10.0.0.5"), ("eth0", "198.51.100.127")]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        assert_eq!(f.foreign(), Some("104.16.1.1"));
        assert_eq!(f.reaching(), vec!["198.51.100.127", "10.0.0.5", "104.16.1.1"]);

        let mut f = v4(
            &["104.16.1.1"],
            &[("eth0", "198.51.100.127"), ("eth1", "203.0.113.9")],
        );
        f.default_source = Some("203.0.113.9".into());
        assert_eq!(f.address().as_deref(), Some("203.0.113.9"));
        f.default_source = Some("10.8.0.2".into());
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        f.default_source = None;
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
    }

    #[test]
    fn behind_nat_the_hostnames_address_is_the_servers_public_one() {
        let f = v4(&["198.51.100.127"], &[("ens5", "172.31.20.4")]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        assert_eq!(f.foreign(), None);
        assert_eq!(f.reaching(), vec!["198.51.100.127", "172.31.20.4"]);
        let f = v4(&["198.51.100.127"], &[]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
    }

    #[test]
    fn without_a_resolving_hostname_only_a_public_interface_address_counts_owner_2026_12_23() {
        let f = v4(&[], &[("eth0", "10.0.0.5"), ("eth0", "198.51.100.127")]);
        assert_eq!(f.address().as_deref(), Some("198.51.100.127"));
        let f = v4(&[], &[("eth0", "10.0.0.5")]);
        assert_eq!(f.address(), None);
        assert_eq!(f.reaching(), vec!["10.0.0.5"]);
        assert_eq!(f.foreign(), None);
        assert_eq!(v4(&[], &[]).address(), None);
    }

    #[test]
    fn a_server_has_ipv4_with_a_public_address_or_a_route_out() {
        assert!(v4(&[], &[("ens5", "172.31.20.4")]).connected());
        let mut f = v4(&[], &[("eth0", "198.51.100.127")]);
        f.default_source = None;
        assert!(f.connected());
        let mut f = v4(&[], &[("tailscale0", "100.101.102.103")]);
        f.default_source = None;
        assert!(!f.connected());
        assert!(!Ipv4Facts::default().connected());
        assert!(says_no_route("RTNETLINK answers: Network is unreachable"));
        assert!(!says_no_route("Cannot allocate memory"));
    }

    #[test]
    fn docker_devices_are_not_this_servers_addresses() {
        for dev in ["docker0", "docker_gwbridge", "br-0a1b2c3d4e5f", "veth1a2b3c@if7"] {
            assert!(is_docker_device(dev), "{dev}");
        }
        for dev in ["eth0", "ens3", "br-lan", "br0", "tailscale0", "bond0"] {
            assert!(!is_docker_device(dev), "{dev}");
        }
        let out = "3: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\n\
                   4: br-0a1b2c3d4e5f    inet 172.18.0.1/16 brd 172.18.255.255 scope global br-0a1b2c3d4e5f\n";
        assert!(parse_interface_ipv4s(out).is_empty());
        assert_eq!(pick_interface_ipv4(out), None);
    }

    #[test]
    fn a_public_dns_answer_keeps_only_public_addresses() {
        let out = "alias.example.net.\n198.51.100.127\n10.0.0.5\n198.51.100.127\n";
        assert_eq!(parse_dig_ipv4s(out), vec!["198.51.100.127"]);
        assert!(parse_dig_ipv4s("").is_empty());
    }

    #[test]
    fn ip_route_get_names_the_source_address_and_the_device() {
        let plain = "1.1.1.1 via 172.31.1.1 dev eth0 src 203.0.113.5 uid 0 \n    cache \n";
        assert_eq!(route_field(plain, "src").as_deref(), Some("203.0.113.5"));
        assert_eq!(route_field(plain, "dev").as_deref(), Some("eth0"));
        let from = "1.1.1.1 from 203.0.113.9 via 203.0.113.1 dev eth1 table 100 uid 0 \n    cache \n";
        assert_eq!(route_field(from, "dev").as_deref(), Some("eth1"));
        assert_eq!(route_field(from, "src"), None);
        assert_eq!(route_field("RTNETLINK answers: Network is unreachable", "src"), None);
        assert_eq!(route_field("", "dev"), None);
    }

    #[test]
    fn interface_ipv6s_leave_out_addresses_that_come_and_go() {
        let out = "1: lo    inet6 2001:db8::99/128 scope global \\       valid_lft forever preferred_lft forever\n\
                   2: eth0    inet6 2001:db8:1::1/64 scope global \\       valid_lft forever preferred_lft forever\n\
                   2: eth0    inet6 2001:db8:1:0:5054:ff:fe12:3456/64 scope global dynamic mngtmpaddr noprefixroute \\       valid_lft 86395sec preferred_lft 14395sec\n\
                   2: eth0    inet6 2001:db8:1:0:a1b2:c3d4:e5f6:789/64 scope global temporary dynamic \\       valid_lft 600sec preferred_lft 300sec\n\
                   2: eth0    inet6 2001:db8:1::dead/64 scope global tentative \\       valid_lft forever preferred_lft forever\n\
                   2: eth0    inet6 2001:db8:1::beef/64 scope global deprecated \\       valid_lft 100sec preferred_lft 0sec\n\
                   2: eth0    inet6 2001:DB8:1::1/64 scope global \\       valid_lft forever preferred_lft forever\n";
        assert_eq!(
            parse_interface_ipv6s(out),
            vec!["2001:db8:1::1".to_string(), "2001:db8:1:0:5054:ff:fe12:3456".to_string()]
        );
        assert!(parse_interface_ipv6s("").is_empty());
    }

    #[test]
    fn interface_ipv4s_list_every_address_but_lo() {
        let out = "1: lo    inet 10.255.255.254/32 brd 10.255.255.254 scope global lo\n\
                   2: eth0    inet 198.51.100.127/24 brd 198.51.100.255 scope global eth0\n\
                   2: eth0    inet 203.0.113.9/32 scope global secondary eth0:1\n\
                   3: ens10    inet 10.0.0.5/32 brd 10.0.0.5 scope global dynamic ens10\\       valid_lft 80000sec preferred_lft 80000sec\n\
                   2: eth0    inet 198.51.100.127/24 brd 198.51.100.255 scope global eth0\n";
        assert_eq!(
            parse_interface_ipv4s(out),
            vec![
                ("eth0".to_string(), "198.51.100.127".to_string()),
                ("eth0".to_string(), "203.0.113.9".to_string()),
                ("ens10".to_string(), "10.0.0.5".to_string()),
            ]
        );
        assert!(parse_interface_ipv4s("").is_empty());
    }

    #[test]
    fn a_published_ipv6_counts_only_when_it_is_on_an_interface() {
        let mut facts = Ipv6Facts {
            host: "panel.example.com".into(),
            published: Some("2001:db8:1::1".into()),
            on_interfaces: vec!["2001:db8:1::1".into(), "2001:db8:1::2".into()],
            setting: String::new(),
        };
        assert_eq!(facts.usable().as_deref(), Some("2001:db8:1::1"));
        facts.published = Some("2606:4700::6810:1".into());
        assert_eq!(facts.usable(), None);
        facts.published = None;
        assert_eq!(facts.usable(), None);
    }

    fn v6(published: Option<&str>, on: &[&str], setting: &str) -> Ipv6Facts {
        Ipv6Facts {
            host: "panel.example.com".into(),
            published: published.map(str::to_string),
            on_interfaces: on.iter().map(|s| s.to_string()).collect(),
            setting: setting.into(),
        }
    }

    #[test]
    fn the_address_in_effect_is_the_choice_else_the_hostnames_else_the_only_one() {
        use super::Ipv6Source as S;
        let two = ["2001:db8:1::1", "2001:db8:1::2"];
        let f = v6(Some("2001:db8:1::1"), &two, "2001:DB8:1:0::2");
        assert_eq!(f.in_effect(), (Some("2001:db8:1::2".into()), S::Setting));
        let f = v6(Some("2001:db8:1::1"), &two, "2001:db8:9::9");
        assert_eq!(f.in_effect(), (None, S::None));
        assert_eq!(f.own(), vec!["2001:db8:1::1", "2001:db8:1::2", "2001:db8:9::9"]);
        let f = v6(Some("2001:db8:1::2"), &two, "");
        assert_eq!(f.in_effect(), (Some("2001:db8:1::2".into()), S::Hostname));
        let f = v6(Some("2606:4700::1"), &two, "");
        assert_eq!(f.in_effect(), (None, S::None));
        assert_eq!(f.own(), vec!["2001:db8:1::1", "2001:db8:1::2"]);
        let f = v6(Some("2606:4700::1"), &["fd00::5", "2001:db8:1::1"], "");
        assert_eq!(f.in_effect(), (Some("2001:db8:1::1".into()), S::Interface));
        let f = v6(None, &["2001:db8:1::1"], "");
        assert_eq!(f.address().as_deref(), Some("2001:db8:1::1"));
        assert_eq!(f.in_effect().1, S::Interface);
        assert_eq!(v6(None, &[], "").in_effect(), (None, S::None));
        assert_eq!(v6(None, &["fd00::5"], "").in_effect(), (None, S::None));
        assert_eq!(v6(None, &["fd00::5"], "fd00::5").in_effect(), (Some("fd00::5".into()), S::Setting));
        assert_eq!(v6(None, &["2001:db8:1::1"], "nonsense").in_effect().1, S::Interface);
        assert!(is_ula("fd12::1") && is_ula("fc00::1") && !is_ula("2001:db8::1") && !is_ula("x"));
    }

    #[test]
    fn interface_ipv6s_come_with_their_device() {
        let out = "2: eth0    inet6 2001:db8:1::1/64 scope global \\       valid_lft forever preferred_lft forever\n\
                   3: ens10    inet6 fd00::5/64 scope global \\       valid_lft forever preferred_lft forever\n\
                   1: lo    inet6 2001:db8::99/128 scope global \\       valid_lft forever preferred_lft forever\n\
                   2: eth0    inet6 2001:db8:1::9/64 scope global temporary dynamic \\       valid_lft 600sec preferred_lft 300sec\n";
        assert_eq!(
            parse_interface_ipv6_devices(out),
            vec![
                ("eth0".to_string(), "2001:db8:1::1".to_string()),
                ("ens10".to_string(), "fd00::5".to_string()),
            ]
        );
    }

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn a_lookup_answer_counts_only_when_public() {
        assert!(public_ipv4s(ips(&["127.0.1.1"]).into_iter()).is_empty());
        assert!(public_ipv4s(ips(&["10.0.0.5", "::1"]).into_iter()).is_empty());
        assert_eq!(
            public_ipv4s(
                ips(&["127.0.1.1", "198.51.100.127", "2001:db8::1", "203.0.113.9", "198.51.100.127"])
                    .into_iter()
            ),
            vec!["198.51.100.127", "203.0.113.9"]
        );
    }

    #[test]
    fn interfaces_give_the_public_address_else_the_first_private_never_lo() {
        let vps = "1: lo    inet 127.0.0.1/8 scope host lo\n\
                   2: eth0    inet 198.51.100.127/24 brd 198.51.100.255 scope global eth0\n";
        assert_eq!(pick_interface_ipv4(vps).as_deref(), Some("198.51.100.127"));
        let private_first = "2: ens3    inet 10.0.0.5/24 brd 10.0.0.255 scope global ens3\n\
                             3: ens4    inet 203.0.113.9/24 brd 203.0.113.255 scope global ens4\n";
        assert_eq!(pick_interface_ipv4(private_first).as_deref(), Some("203.0.113.9"));
        let wsl = "1: lo    inet 10.255.255.254/32 brd 10.255.255.254 scope global lo\n\
                   2: eth0    inet 172.20.130.192/20 brd 172.20.143.255 scope global eth0\n";
        assert_eq!(pick_interface_ipv4(wsl).as_deref(), Some("172.20.130.192"));
        assert_eq!(pick_interface_ipv4(""), None);
    }

    #[tokio::test]
    async fn a_loopback_seed_is_ignored_a_private_one_kept() {
        assert_ne!(
            resolve_ipv4(Some("127.0.1.1"), "198.51.100.127").await.as_deref(),
            Some("127.0.1.1")
        );
        assert_eq!(resolve_ipv4(Some("10.1.2.3"), "x").await.as_deref(), Some("10.1.2.3"));
        assert_eq!(resolve_ipv6(Some("::1"), "2001:db8::7").await.as_deref(), Some("2001:db8::7"));
    }

    #[tokio::test]
    #[ignore]
    async fn the_own_hostname_never_resolves_to_loopback() {
        let out = std::process::Command::new("hostname").arg("-f").output().unwrap();
        let fqdn = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let got = resolve_ipv4(None, &fqdn).await;
        println!("{fqdn} -> {got:?}");
        assert!(got.is_some_and(|ip| !ip.starts_with("127.")));
    }
}
