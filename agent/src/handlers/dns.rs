use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::OkResponse;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use mysql_async::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize)]
pub struct ZoneRow {
    pub id: u32,
    pub name: String,
    pub r#type: String,
    pub records: u32,
    /// IPv6 is on for the zone (`ipv6_enabled`).
    pub ipv6: bool,
    /// Why IPv6 is off although it was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Deserialize)]
pub struct CreateZone {
    pub name: String,
    #[serde(default)]
    pub seed_ip: Option<String>,
    /// IPv6 on or off for the new zone; None follows `ipv6.new_domains`.
    #[serde(default)]
    pub ipv6: Option<bool>,
}

#[derive(Serialize)]
pub struct RecordRow {
    pub id: u32,
    pub name: String,
    pub r#type: String,
    pub content: String,
    pub ttl: u32,
    pub prio: u32,
    pub disabled: bool,
}

#[derive(Deserialize)]
pub struct CreateRecord {
    pub name: String,
    pub r#type: String,
    pub content: String,
    #[serde(default = "default_ttl")]
    pub ttl: u32,
    #[serde(default)]
    pub prio: u32,
}

fn default_ttl() -> u32 {
    3600
}

#[derive(Deserialize)]
pub struct UpdateRecord {
    pub content: Option<String>,
    pub ttl: Option<u32>,
    pub disabled: Option<bool>,
    pub prio: Option<u32>,
    /// New record name. Accepts the same forms as `CreateRecord.name`:
    ///   - "@" or empty → the zone apex
    ///   - already ends in `<zone>` → used verbatim
    ///   - a label → `<label>.<zone>` is stored
    /// The zone is looked up from the record's existing `domain_id`, so the
    /// caller doesn't need to supply it (and can't accidentally move a
    /// record across zones from this endpoint).
    pub name: Option<String>,
    /// New record type (e.g. switch A → CNAME). Validated against the same
    /// allow-list as `CreateRecord.type`. The content field is independent;
    /// callers that change A → CNAME should also send `content` so the cell
    /// value isn't a stale IP string.
    pub r#type: Option<String>,
}

const PDNS_DB: &str = "pdns";
const DKIM_DIR: &str = "/var/lib/rspamd/dkim";
const DKIM_SELECTOR: &str = "default";

static PDNS_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Build the canonical SPF TXT content for a zone given the resolved server
/// IPs. Always hard-fail (`-all`) — operators relax to `~all` by editing the
/// record manually if they need to. The `mx` mechanism stays so receivers
/// still accept mail from whatever MX is published; the explicit `ip4:` and
/// `ip6:` mechanisms anchor the policy to the panel's actual addresses so
/// reputation services and forwarders can attribute the traffic correctly.
pub(crate) fn format_spf(v4: Option<&str>, v6: Option<&str>) -> String {
    let mut parts = String::from("v=spf1 mx");
    if let Some(ip) = v4 {
        parts.push_str(" ip4:");
        parts.push_str(ip);
    }
    if let Some(ip) = v6 {
        parts.push_str(" ip6:");
        parts.push_str(ip);
    }
    parts.push_str(" -all");
    format!("\"{parts}\"")
}

pub(crate) const PDNS_SCHEMA: &str = include_str!("pdns_schema.sql");

/// Reads the `dns.ns_pair` setting from `panel.db`. If set as
/// `ns1.host,ns2.host`, returns the parsed pair (lowercased, no trailing dot).
/// If unset, malformed, or empty, returns None — callers fall back to the
/// per-zone default (`ns1.<zone>`, `ns2.<zone>`).
pub(crate) fn resolve_ns_pair(panel_db: &crate::db::PanelDb) -> Option<(String, String)> {
    let raw: String = panel_db
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'dns.ns_pair'",
                [],
                |row| row.get::<_, String>(0),
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(String::new()),
                other => Err(other),
            })
        })
        .ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let parts: Vec<&str> = raw.split(',').map(|s| s.trim()).collect();
    if parts.len() != 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some((
        parts[0].trim_end_matches('.').to_lowercase(),
        parts[1].trim_end_matches('.').to_lowercase(),
    ))
}

/// Returns the NS pair to use for a given zone — the configured shared pair
/// if set, otherwise the per-zone default.
pub(crate) fn ns_pair_for(zone: &str, panel_db: &crate::db::PanelDb) -> (String, String) {
    resolve_ns_pair(panel_db).unwrap_or_else(|| (format!("ns1.{zone}"), format!("ns2.{zone}")))
}

/// True if the NS hostname lives inside this zone (and therefore needs an
/// in-zone A record). False for an external NS host like
/// `ns1.example.net` when reconciling `example.com`.
pub(crate) fn ns_in_zone(ns_host: &str, zone: &str) -> bool {
    ns_host == zone || ns_host.ends_with(&format!(".{zone}"))
}

pub(crate) async fn pdns_conn(state: &AppState) -> AgentResult<mysql_async::Conn> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    match conn.query_drop(format!("USE `{PDNS_DB}`")).await {
        Ok(()) => Ok(conn),
        Err(e) if is_unknown_database(&e) => {
            ensure_pdns_schema(state).await?;
            let mut conn = state.mariadb.pool().get_conn().await?;
            conn.query_drop(format!("USE `{PDNS_DB}`")).await?;
            Ok(conn)
        }
        Err(e) => Err(e.into()),
    }
}

fn is_unknown_database(e: &mysql_async::Error) -> bool {
    matches!(
        e,
        mysql_async::Error::Server(mysql_async::ServerError { code: 1049, .. })
    )
}

async fn ensure_pdns_schema(state: &AppState) -> AgentResult<()> {
    if PDNS_INITIALIZED.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut conn = state.mariadb.pool().get_conn().await?;
    conn.query_drop(format!(
        "CREATE DATABASE IF NOT EXISTS `{PDNS_DB}` \
         CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
    ))
    .await?;
    conn.query_drop(format!("USE `{PDNS_DB}`")).await?;
    for stmt in PDNS_SCHEMA.split(";\n") {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        conn.query_drop(trimmed).await?;
    }
    PDNS_INITIALIZED.store(true, Ordering::Release);
    tracing::info!("pdns schema bootstrapped");
    Ok(())
}

/// Just the names of managed PowerDNS zones — cheap helper for other handlers
/// that need to check parent-zone existence without paying for the per-zone
/// record-count query that `list_zones` does.
pub(crate) async fn list_zone_names(state: &AppState) -> AgentResult<Vec<String>> {
    let mut conn = pdns_conn(state).await?;
    let rows: Vec<String> = conn
        .query("SELECT name FROM domains ORDER BY name")
        .await?;
    Ok(rows)
}

pub async fn list_zones(State(state): State<AppState>) -> AgentResult<Json<Vec<ZoneRow>>> {
    let mut conn = pdns_conn(&state).await?;
    let rows: Vec<(u32, String, String)> = conn
        .query("SELECT id, name, type FROM domains ORDER BY name")
        .await?;
    let own_v6 = own_ipv6s_quick(&state.panel_db).await;
    let ipv6 = ipv6_states_on(&mut conn, &own_v6).await?;
    let mut zones = Vec::with_capacity(rows.len());
    for (id, name, ty) in rows {
        let count: u32 = conn
            .exec_first("SELECT COUNT(*) FROM records WHERE domain_id = ?", (id,))
            .await?
            .unwrap_or(0);
        zones.push(ZoneRow {
            id,
            ipv6: ipv6.get(&name).is_some_and(|z| z.enabled),
            name,
            r#type: ty,
            records: count,
            note: None,
        });
    }
    Ok(Json(zones))
}

pub async fn create_zone(
    State(state): State<AppState>,
    Json(req): Json<CreateZone>,
) -> AgentResult<Json<ZoneRow>> {
    let zone = create_zone_inner(&state, req).await?;
    if let Some(problem) = crate::handlers::mail::publish_for_new_zone(&state, &zone.name).await {
        tracing::warn!("zone {} created, but {problem}", zone.name);
    }
    Ok(Json(zone))
}

/// The NS records at the apex of `zone` as this panel's PowerDNS serves them,
/// lowercased without the trailing dot. None when the zone is not hosted here.
pub(crate) async fn zone_ns(state: &AppState, zone: &str) -> Option<Vec<String>> {
    let mut conn = pdns_conn(state).await.ok()?;
    let id: u32 = conn
        .exec_first("SELECT id FROM domains WHERE name = ?", (zone,))
        .await
        .ok()??;
    let rows: Vec<String> = conn
        .exec(
            "SELECT content FROM records \
             WHERE domain_id = ? AND name = ? AND type = 'NS' AND COALESCE(disabled, 0) = 0",
            (id, zone),
        )
        .await
        .unwrap_or_default();
    Some(
        rows.iter()
            .map(|c| c.trim_end_matches('.').to_lowercase())
            .collect(),
    )
}

#[derive(Deserialize)]
pub struct NsPairQuery {
    #[serde(default)]
    pub zone: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct NsPairView {
    pub mode: &'static str,
    pub ns1: Option<String>,
    pub ns2: Option<String>,
    pub server_ipv4: Option<String>,
    pub server_ipv6: Option<String>,
    pub zone: Option<ZoneNsView>,
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ZoneNsView {
    pub name: String,
    pub hosted_here: bool,
    pub served_ns: Vec<String>,
    pub ipv6: bool,
    pub glue: Vec<GlueHost>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct GlueHost {
    pub host: String,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ZoneNsFacts {
    pub name: String,
    pub served_ns: Option<Vec<String>>,
    pub ipv6: bool,
}

pub(crate) fn normalize_zone(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_lowercase()
}

pub async fn ns_pair(
    State(state): State<AppState>,
    Query(q): Query<NsPairQuery>,
) -> AgentResult<Json<NsPairView>> {
    let zone = match q.zone.as_deref().map(normalize_zone) {
        Some(z) if z.is_empty() => None,
        Some(z) if !is_valid_zone(&z) => {
            return Err(AgentError::Invalid("invalid zone name".into()));
        }
        other => other,
    };
    let shared = resolve_ns_pair(&state.panel_db);
    let (v4, v6) = tokio::join!(
        crate::server_ip::resolve_ipv4(None, &state.config.panel_host),
        crate::server_ip::server_ipv6(&state.panel_db, &state.config.panel_host),
    );
    let facts = match zone {
        Some(name) => Some(zone_ns_facts(&state, name, v6.is_some()).await),
        None => None,
    };
    Ok(Json(ns_pair_view(shared, facts, v4, v6)))
}

async fn zone_ns_facts(state: &AppState, name: String, server_has_v6: bool) -> ZoneNsFacts {
    let served_ns = zone_ns(state, &name).await;
    let ipv6 = match served_ns {
        Some(_) => hosted_zone_ipv6(state, &name).await.unwrap_or(false),
        None => server_has_v6 && crate::server_ip::ipv6_new_domains(&state.panel_db),
    };
    ZoneNsFacts {
        name,
        served_ns,
        ipv6,
    }
}

async fn hosted_zone_ipv6(state: &AppState, zone: &str) -> AgentResult<bool> {
    let own_v6 = own_ipv6s_quick(&state.panel_db).await;
    let mut conn = pdns_conn(state).await?;
    let id = domain_id_of(&mut conn, zone).await?;
    Ok(zone_ipv6_on(&mut conn, id, zone, &own_v6).await?.0)
}

pub(crate) fn ns_pair_view(
    shared: Option<(String, String)>,
    zone: Option<ZoneNsFacts>,
    v4: Option<String>,
    v6: Option<String>,
) -> NsPairView {
    let mode = if shared.is_some() { "shared" } else { "per_zone" };
    let mut notes: Vec<String> = Vec::new();
    let pair = match (&shared, &zone) {
        (Some(p), _) => Some(p.clone()),
        (None, Some(z)) => Some((format!("ns1.{}", z.name), format!("ns2.{}", z.name))),
        (None, None) => None,
    };
    if let Some((ns1, ns2)) = &shared {
        notes.push(format!(
            "Every zone uses {ns1} and {ns2}. Their own domain needs the child name servers, once."
        ));
    } else if zone.is_none() {
        notes.push(
            "Each zone uses ns1 and ns2 under its own name. Ask about one zone to see the names to register for it."
                .to_string(),
        );
    }
    let zone_view = zone.map(|z| {
        let pair = pair.clone().unwrap_or_default();
        let glue: Vec<GlueHost> = in_zone_ns(&z.name, &pair)
            .into_iter()
            .map(|host| GlueHost {
                host,
                ipv4: v4.clone(),
                ipv6: if z.ipv6 { v6.clone() } else { None },
            })
            .collect();
        zone_notes(&z, &pair, &glue, v4.as_deref(), &mut notes);
        ZoneNsView {
            hosted_here: z.served_ns.is_some(),
            served_ns: z.served_ns.clone().unwrap_or_default(),
            ipv6: z.ipv6,
            glue,
            name: z.name,
        }
    });
    notes.push("Both names are this one server; there is no second name server.".to_string());
    let (ns1, ns2) = match pair {
        Some((a, b)) => (Some(a), Some(b)),
        None => (None, None),
    };
    NsPairView {
        mode,
        ns1,
        ns2,
        server_ipv4: v4,
        server_ipv6: v6,
        zone: zone_view,
        notes,
    }
}

fn zone_notes(
    z: &ZoneNsFacts,
    pair: &(String, String),
    glue: &[GlueHost],
    v4: Option<&str>,
    notes: &mut Vec<String>,
) {
    let name = &z.name;
    match &z.served_ns {
        None => notes.push(format!(
            "{name} is not hosted on this server yet. Add it on the Domains page before switching its name servers."
        )),
        Some(served) => {
            let mut have: Vec<&str> = served.iter().map(String::as_str).collect();
            let mut want = vec![pair.0.as_str(), pair.1.as_str()];
            have.sort_unstable();
            want.sort_unstable();
            if have != want {
                let shown = if served.is_empty() {
                    "no name servers".to_string()
                } else {
                    served.join(" and ")
                };
                notes.push(format!(
                    "This server serves {shown} for {name}, not {} and {}. Reconcile the zone on the Domains page.",
                    pair.0, pair.1
                ));
            }
        }
    }
    if glue.is_empty() {
        return;
    }
    let hosts: Vec<&str> = glue.iter().map(|g| g.host.as_str()).collect();
    let hosts = hosts.join(" and ");
    match v4 {
        Some(ip) => {
            let both = if glue.len() > 1 { "both pointing" } else { "pointing" };
            notes.push(format!(
                "Register {hosts} as child name servers at the registrar, {both} at {ip}, before switching the domain's name servers."
            ));
            if let Some(ip6) = glue.first().and_then(|g| g.ipv6.as_deref()) {
                notes.push(format!("Give them the IPv6 address {ip6} as well."));
            }
        }
        None => notes.push(format!(
            "{hosts} need child name servers at the registrar, but this server's IPv4 address is not known, so the address to give them cannot be named here."
        )),
    }
}

/// Programmatic counterpart to `create_zone` for in-agent callers (e.g.
/// the panel-host setup task in `system.rs`). Same behavior, no Axum
/// extractors.
pub(crate) async fn create_zone_inner(
    state: &AppState,
    req: CreateZone,
) -> AgentResult<ZoneRow> {
    let name = req.name.trim().trim_end_matches('.').to_lowercase();
    if !is_valid_zone(&name) {
        return Err(AgentError::Invalid("invalid zone name".into()));
    }
    let server_ip = crate::server_ip::resolve_ipv4(
        req.seed_ip.as_deref(),
        &state.config.panel_host,
    )
    .await;
    // IPv6 as asked, else the server-wide default for new domains; only
    // with an address to publish.
    let asked = req
        .ipv6
        .unwrap_or_else(|| crate::server_ip::ipv6_new_domains(&state.panel_db));
    let server_ip_v6 = match asked {
        true => crate::server_ip::server_ipv6(&state.panel_db, &state.config.panel_host).await,
        false => None,
    };
    let ipv6 = server_ip_v6.is_some();
    let note = (req.ipv6 == Some(true) && !ipv6).then(|| {
        format!("IPv6 is off for {name}: this server has no IPv6 address to publish. {SET_ADDRESS}")
    });

    // One transaction: a zone that fails half-way is not left behind with
    // some of its records.
    let mut conn = pdns_conn(state).await?;
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    tx.exec_drop(
        "INSERT INTO domains (name, type) VALUES (?, 'NATIVE')",
        (&name,),
    )
    .await?;
    let id: u32 = tx
        .exec_first("SELECT id FROM domains WHERE name = ?", (&name,))
        .await?
        .ok_or_else(|| AgentError::Other(anyhow::anyhow!("zone not found after insert")))?;

    let (ns1, ns2) = ns_pair_for(&name, &state.panel_db);
    let soa_content = format!(
        "{ns1} hostmaster.{name} {} 10800 3600 604800 3600",
        chrono::Utc::now().format("%Y%m%d%H")
    );
    insert_record(&mut tx, id, &name, "SOA", &soa_content, 0).await?;
    insert_record(&mut tx, id, &name, "NS", &ns1, 0).await?;
    insert_record(&mut tx, id, &name, "NS", &ns2, 0).await?;

    let mut records = 3u32;
    if let Some(ip) = &server_ip {
        insert_record(&mut tx, id, &name, "A", ip, 0).await?;
        insert_record(&mut tx, id, &format!("www.{name}"), "A", ip, 0).await?;
        insert_record(&mut tx, id, &format!("mail.{name}"), "A", ip, 0).await?;
        records += 3;
        // Only seed A records for the NS hostnames when they live inside
        // this zone (per-zone NS mode). With a shared NS pair (e.g.
        // ns1.example.net), the A records belong in that other
        // zone, not this one.
        if ns_in_zone(&ns1, &name) {
            insert_record(&mut tx, id, &ns1, "A", ip, 0).await?;
            records += 1;
        }
        if ns_in_zone(&ns2, &name) {
            insert_record(&mut tx, id, &ns2, "A", ip, 0).await?;
            records += 1;
        }
        insert_record(
            &mut tx,
            id,
            &name,
            "CAA",
            "0 issue \"letsencrypt.org\"",
            0,
        )
        .await?;
        records += 1;
    } else {
        tracing::warn!(
            zone = %name,
            "no server IPv4 resolved; seeding only SOA + NS records"
        );
    }

    if let Some(ip6) = &server_ip_v6 {
        insert_record(&mut tx, id, &name, "AAAA", ip6, 0).await?;
        insert_record(&mut tx, id, &format!("www.{name}"), "AAAA", ip6, 0).await?;
        insert_record(&mut tx, id, &format!("mail.{name}"), "AAAA", ip6, 0).await?;
        records += 3;
        if ns_in_zone(&ns1, &name) {
            insert_record(&mut tx, id, &ns1, "AAAA", ip6, 0).await?;
            records += 1;
        }
        if ns_in_zone(&ns2, &name) {
            insert_record(&mut tx, id, &ns2, "AAAA", ip6, 0).await?;
            records += 1;
        }
    }
    // Stored either way, so the zone keeps it whatever its records say later.
    store_ipv6(&mut tx, id, ipv6).await?;
    tx.commit().await?;
    zones_changed(&name).await;

    Ok(ZoneRow {
        id,
        name,
        r#type: "NATIVE".into(),
        records,
        ipv6,
        note,
    })
}

/// Types of the records already at `name` in the zone, except `exclude_id`.
async fn types_at<Q: Queryable>(
    conn: &mut Q,
    domain_id: u32,
    name: &str,
    exclude_id: Option<u32>,
) -> AgentResult<Vec<String>> {
    let rows: Vec<(u32, String)> = conn
        .exec(
            "SELECT id, type FROM records WHERE domain_id = ? AND name = ?",
            (domain_id, name),
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter(|(id, _)| Some(*id) != exclude_id)
        .map(|(_, t)| t.to_uppercase())
        .collect())
}

/// Is `name` a CNAME? Automatic writers (SSL preflight A/AAAA, reconcile,
/// mail records) skip such a name instead of adding a record next to it.
pub(crate) async fn cname_at<Q: Queryable>(
    conn: &mut Q,
    domain_id: u32,
    name: &str,
) -> AgentResult<bool> {
    Ok(types_at(conn, domain_id, name, None)
        .await?
        .iter()
        .any(|t| t == "CNAME"))
}

/// DNS allows a CNAME only as the single record at its name, and never at the
/// zone apex, where the SOA and NS records live. The panel accepted both: a
/// CNAME added next to a domain's apex MX and SPF (2026-09) made
/// resolvers follow it and silently rerouted that domain's mail. Refuses a
/// write that would break the rule, for the record `exclude_id` (an edit)
/// or a new one (None).
async fn check_cname_rules(
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    zone: &str,
    name: &str,
    rtype: &str,
    exclude_id: Option<u32>,
) -> AgentResult<()> {
    let others = types_at(conn, domain_id, name, exclude_id).await?;
    if rtype == "CNAME" {
        if name == zone {
            return Err(AgentError::Invalid(format!(
                "a CNAME cannot be at the zone apex ({zone}): it would hide the zone's SOA, NS, MX and TXT records. \
                 Use A/AAAA records, or a redirect to move a website"
            )));
        }
        if !others.is_empty() {
            return Err(AgentError::Invalid(format!(
                "{name} already has {} record(s); a CNAME must be the only record at its name",
                others.join(", ")
            )));
        }
    } else if others.iter().any(|t| t == "CNAME") {
        return Err(AgentError::Invalid(format!(
            "{name} is a CNAME; remove it before adding a {rtype} record there"
        )));
    }
    Ok(())
}

async fn insert_record<Q: Queryable>(
    conn: &mut Q,
    domain_id: u32,
    name: &str,
    rtype: &str,
    content: &str,
    prio: u32,
) -> AgentResult<()> {
    conn.exec_drop(
        "INSERT INTO records (domain_id, name, type, content, ttl, prio, disabled)
         VALUES (?, ?, ?, ?, 3600, ?, 0)",
        (domain_id, name, rtype, content, prio),
    )
    .await?;
    Ok(())
}

#[derive(Default, Serialize)]
pub struct ReconcileResp {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub non_standard_extras: Vec<String>,
    /// AAAA records of this server taken out because IPv6 is off for the zone.
    pub removed: Vec<String>,
}

/// Bring an existing PowerDNS zone up to the panel's standard shape.
///
/// Never deletes user-added records, with one exception: in a zone the
/// operator switched IPv6 off for, AAAA records that name this server go
/// (`plan_ipv6`). A zone that only counts as off keeps what it has
/// (`removes_ipv6`). An AAAA that points elsewhere is never touched. Records
/// that don't fit
/// the standard template are reported under `non_standard_extras` so the
/// operator can clean them up by hand if they want.
///
/// Targets the same record set `create_zone` seeds, plus the per-mail-domain
/// DKIM/SPF/DMARC/MX rows if a row exists in `mail.virtual_domains` for the
/// zone. The AAAA records and the SPF `ip6:` term follow the zone's IPv6
/// choice: on adds what on means, off removes it. Reconcile used to add
/// them to every zone, and so put back AAAA records an operator had deleted.
pub async fn reconcile_zone(
    State(state): State<AppState>,
    Path(zone): Path<String>,
) -> AgentResult<Json<ReconcileResp>> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    if !is_valid_zone(&zone) {
        return Err(AgentError::Invalid("invalid zone".into()));
    }
    let mut conn = pdns_conn(&state).await?;
    let domain_id: u32 = conn
        .exec_first("SELECT id FROM domains WHERE name = ?", (&zone,))
        .await?
        .ok_or(AgentError::NotFound)?;

    let (ns1, ns2) = ns_pair_for(&zone, &state.panel_db);
    let own = own_addrs(&state).await;
    let server_ip = own.v4.clone();
    let has_mail = mail_domain_exists(&mut conn, &zone).await;
    let dkim_pubkey = if has_mail {
        read_dkim_pubkey(&zone).await.ok()
    } else {
        None
    };

    let mut report = ReconcileResp::default();

    // SOA — single record per zone, identify by type alone. Only consider it
    // changed if the primary NS field differs from target; otherwise leave
    // the existing serial alone so resolvers don't see spurious bumps.
    let soa_target_primary = ns1.as_str();
    let existing_soa: Option<(u32, String)> = conn
        .exec_first(
            "SELECT id, content FROM records WHERE domain_id = ? AND type = 'SOA' LIMIT 1",
            (domain_id,),
        )
        .await?;
    let soa_target = format!(
        "{} hostmaster.{} {} 10800 3600 604800 3600",
        soa_target_primary,
        zone,
        chrono::Utc::now().format("%Y%m%d%H")
    );
    match existing_soa {
        Some((id, content)) => {
            let existing_primary = content
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('.')
                .to_lowercase();
            if existing_primary == soa_target_primary {
                report.unchanged.push(format!("SOA {zone}"));
            } else {
                conn.exec_drop(
                    "UPDATE records SET content = ?, ttl = 3600, disabled = 0 WHERE id = ?",
                    (&soa_target, id),
                )
                .await?;
                report.updated.push(format!("SOA {zone}"));
            }
        }
        None => {
            insert_record(&mut conn, domain_id, &zone, "SOA", &soa_target, 0).await?;
            report.added.push(format!("SOA {zone}"));
        }
    }

    // NS — there are two at the apex, identify by content. Insert any that
    // are missing; leave any extras alone (they surface in non_standard_extras).
    let existing_ns_contents: Vec<String> = conn
        .exec(
            "SELECT content FROM records WHERE domain_id = ? AND name = ? AND type = 'NS'",
            (domain_id, &zone),
        )
        .await?;
    let existing_ns_lower: Vec<String> = existing_ns_contents
        .iter()
        .map(|c| c.trim_end_matches('.').to_lowercase())
        .collect();
    for ns_host in [&ns1, &ns2] {
        if existing_ns_lower.iter().any(|c| c == ns_host) {
            report.unchanged.push(format!("NS {zone} → {ns_host}"));
        } else {
            insert_record(&mut conn, domain_id, &zone, "NS", ns_host, 0).await?;
            report.added.push(format!("NS {zone} → {ns_host}"));
        }
    }

    // A records — apex, www, mail, and ns1/ns2 if they're in-zone.
    let mut addr_targets: Vec<String> = vec![
        zone.clone(),
        format!("www.{zone}"),
        format!("mail.{zone}"),
    ];
    if ns_in_zone(&ns1, &zone) {
        addr_targets.push(ns1.clone());
    }
    if ns_in_zone(&ns2, &zone) {
        addr_targets.push(ns2.clone());
    }
    if let Some(ip) = &server_ip {
        for name in &addr_targets {
            upsert_single(&mut conn, domain_id, name, "A", ip, 0, &mut report).await?;
        }
    }

    // AAAA records, and the SPF `ip6:` term of a zone without mail: what
    // the zone's IPv6 choice means (a mail domain's SPF record is written
    // whole below).
    let stored = stored_ipv6(&mut conn, domain_id).await?;
    let records = zone_records(&mut conn, domain_id).await?;
    let ipv6_on = ipv6_enabled(stored, &zone, &records, &own.own_v6);
    // A zone that only counts as off keeps what it has (`removes_ipv6`).
    let plan = if ipv6_on || removes_ipv6(stored) {
        plan_ipv6(&zone, [&ns1, &ns2], has_mail, &records, ipv6_on, &own, !has_mail)
    } else {
        Ipv6Plan::default()
    };
    apply_ipv6(&mut conn, domain_id, &plan, own.v6.as_deref()).await?;
    report.added.extend(plan.add.iter().map(|name| format!("AAAA {name}")));
    report.updated.extend(plan.update.iter().map(|(_, name)| format!("AAAA {name}")));
    report.unchanged.extend(plan.unchanged.iter().map(|name| format!("AAAA {name}")));
    report
        .removed
        .extend(plan.remove.iter().map(|(_, name, content)| format!("AAAA {name} → {content}")));
    if !plan.spf.is_empty() {
        report.updated.push(format!("TXT {zone} (v=spf1, ip6)"));
    }
    if ipv6_on {
        report.non_standard_extras.extend(plan.skipped.iter().cloned());
        if own.v6.is_none() {
            report.non_standard_extras.push(format!(
                "IPv6 is on for {zone}, but this server has no IPv6 address to publish: its AAAA records and SPF record were left as they are"
            ));
        }
    }
    let server_ip_v6 = if ipv6_on {
        own.v6.clone()
    } else if removes_ipv6(stored) {
        None
    } else {
        // Counts as off: the `ip6:` term the SPF record has for this server stays.
        records
            .iter()
            .filter(|r| r.rtype == "TXT" && r.name == zone && txt_has_prefix(&r.content, "\"v=spf1"))
            .find_map(|r| spf_own_ip6(&r.content, &own.own_v6))
    };

    // CAA at apex.
    upsert_single(
        &mut conn,
        domain_id,
        &zone,
        "CAA",
        "0 issue \"letsencrypt.org\"",
        0,
        &mut report,
    )
    .await?;

    // Mail records (only if this zone has a mail domain configured).
    if has_mail {
        upsert_single(
            &mut conn,
            domain_id,
            &zone,
            "MX",
            &format!("mail.{zone}"),
            10,
            &mut report,
        )
        .await?;
        // With IPv6 on and no address to name, the `ip6:` term it has stays.
        if !(ipv6_on && own.v6.is_none()) {
            let spf_target = format_spf(server_ip.as_deref(), server_ip_v6.as_deref());
            upsert_txt_by_prefix(
                &mut conn,
                domain_id,
                &zone,
                "\"v=spf1",
                &spf_target,
                &mut report,
            )
            .await?;
        }
        let dmarc_target = format!(
            "\"v=DMARC1; p=none; rua=mailto:postmaster@{zone}\""
        );
        upsert_txt_by_prefix(
            &mut conn,
            domain_id,
            &format!("_dmarc.{zone}"),
            "\"v=DMARC1",
            &dmarc_target,
            &mut report,
        )
        .await?;
        if let Some(pubkey) = &dkim_pubkey {
            let dkim_target = format!("\"v=DKIM1; k=rsa; p={pubkey}\"");
            upsert_txt_by_prefix(
                &mut conn,
                domain_id,
                &format!("{DKIM_SELECTOR}._domainkey.{zone}"),
                "\"v=DKIM1",
                &dkim_target,
                &mut report,
            )
            .await?;
        }
    }

    // Walk all records and collect anything that doesn't match a known
    // standard slot. Informational — left in the DB untouched.
    let all: Vec<(String, String, String)> = conn
        .exec(
            "SELECT name, type, content FROM records \
             WHERE domain_id = ? AND type IS NOT NULL \
             ORDER BY name, type",
            (domain_id,),
        )
        .await?;
    for (name, rtype, content) in &all {
        if !is_standard_record(name, rtype, content, &zone, &ns1, &ns2, has_mail) {
            let truncated = if content.len() > 80 {
                format!("{}…", &content[..80])
            } else {
                content.clone()
            };
            report
                .non_standard_extras
                .push(format!("{rtype} {name} → {truncated}"));
        }
    }

    Ok(Json(report))
}

async fn mail_domain_exists<Q: Queryable>(conn: &mut Q, zone: &str) -> bool {
    // The `mail` database may not exist yet on a fresh install — treat any
    // error (unknown DB, no row) as "no mail domain". We're still inside the
    // pdns DB context after pdns_conn(), so the cross-database query needs
    // the explicit `mail.` prefix.
    let res: Result<Option<u32>, _> = conn
        .exec_first(
            "SELECT id FROM `mail`.`virtual_domains` WHERE name = ?",
            (zone,),
        )
        .await;
    matches!(res, Ok(Some(_)))
}

pub(crate) async fn read_dkim_pubkey(zone: &str) -> AgentResult<String> {
    let path = std::path::PathBuf::from(format!("{DKIM_DIR}/{zone}.{DKIM_SELECTOR}.key"));
    if !path.exists() {
        return Err(AgentError::Other(anyhow::anyhow!(
            "no DKIM key at {}",
            path.display()
        )));
    }
    let out = exec::run("openssl", ["rsa", "-in", path.to_str().unwrap(), "-pubout"]).await?;
    let b64 = out
        .stdout
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    if b64.is_empty() {
        return Err(AgentError::Other(anyhow::anyhow!("empty DKIM pubkey")));
    }
    Ok(b64)
}

/// Upsert a record where (name, type) is unique in the zone — SOA-like, but
/// generalized to A / CAA / MX. Tracks the outcome on the supplied report.
async fn upsert_single(
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    name: &str,
    rtype: &str,
    content: &str,
    prio: u32,
    report: &mut ReconcileResp,
) -> AgentResult<()> {
    if rtype != "CNAME" && cname_at(conn, domain_id, name).await? {
        report
            .non_standard_extras
            .push(format!("{rtype} {name} not written: {name} is a CNAME"));
        return Ok(());
    }
    let existing: Option<(u32, String, u32)> = conn
        .exec_first(
            "SELECT id, content, prio FROM records \
             WHERE domain_id = ? AND name = ? AND type = ? \
             LIMIT 1",
            (domain_id, name, rtype),
        )
        .await?;
    let label = format!("{rtype} {name}");
    match existing {
        Some((id, existing_content, existing_prio)) => {
            if existing_content == content && existing_prio == prio {
                report.unchanged.push(label);
            } else {
                conn.exec_drop(
                    "UPDATE records SET content = ?, prio = ?, ttl = 3600, disabled = 0 \
                     WHERE id = ?",
                    (content, prio, id),
                )
                .await?;
                report.updated.push(label);
            }
        }
        None => {
            insert_record(conn, domain_id, name, rtype, content, prio).await?;
            report.added.push(label);
        }
    }
    Ok(())
}

/// Upsert a TXT record identified by its content prefix (e.g. `"v=spf1`,
/// `"v=DMARC1`, `"v=DKIM1`). Lets a zone keep other TXT records on the same
/// name (M365 verification tokens, third-party verification, etc.) without
/// the reconcile clobbering them.
async fn upsert_txt_by_prefix(
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    name: &str,
    prefix: &str,
    target_content: &str,
    report: &mut ReconcileResp,
) -> AgentResult<()> {
    if cname_at(conn, domain_id, name).await? {
        report
            .non_standard_extras
            .push(format!("TXT {name} not written: {name} is a CNAME"));
        return Ok(());
    }
    let candidates: Vec<(u32, String)> = conn
        .exec(
            "SELECT id, content FROM records \
             WHERE domain_id = ? AND name = ? AND type = 'TXT'",
            (domain_id, name),
        )
        .await?;
    let matched = candidates.iter().find(|(_, c)| txt_has_prefix(c, prefix));
    let label = format!("TXT {name} ({})", prefix.trim_start_matches('"'));
    match matched {
        Some((id, content)) => {
            if content == target_content {
                report.unchanged.push(label);
            } else {
                conn.exec_drop(
                    "UPDATE records SET content = ?, ttl = 3600, disabled = 0 \
                     WHERE id = ?",
                    (target_content, *id),
                )
                .await?;
                report.updated.push(label);
            }
        }
        None => {
            insert_record(conn, domain_id, name, "TXT", target_content, 0).await?;
            report.added.push(label);
        }
    }
    Ok(())
}

/// Does this TXT content start with `prefix` (`"v=spf1`, `"v=DMARC1`, ...),
/// with or without its opening quote? mail.rs matches the same way: a record
/// stored without quotes got a second SPF record next to it on reconcile, and
/// was replaced in place when the mail domain was created.
fn txt_has_prefix(content: &str, prefix: &str) -> bool {
    content
        .trim_start_matches('"')
        .starts_with(prefix.trim_start_matches('"'))
}

fn is_standard_record(
    name: &str,
    rtype: &str,
    content: &str,
    zone: &str,
    ns1: &str,
    ns2: &str,
    has_mail: bool,
) -> bool {
    let apex = zone;
    let www = format!("www.{zone}");
    let mail = format!("mail.{zone}");
    let dmarc = format!("_dmarc.{zone}");
    let dkim = format!("{DKIM_SELECTOR}._domainkey.{zone}");
    match rtype {
        "SOA" => name == apex,
        "NS" => {
            if name != apex {
                return false;
            }
            let c = content.trim_end_matches('.').to_lowercase();
            c == ns1 || c == ns2
        }
        "A" | "AAAA" => {
            name == apex || name == www || name == mail || name == ns1 || name == ns2
        }
        "CAA" => name == apex && content.contains("letsencrypt.org"),
        "MX" => has_mail && name == apex,
        "TXT" if has_mail => {
            (name == apex && content.starts_with("\"v=spf1"))
                || (name == dmarc && content.starts_with("\"v=DMARC1"))
                || (name == dkim && content.starts_with("\"v=DKIM1"))
        }
        _ => false,
    }
}

pub async fn delete_zone(
    State(state): State<AppState>,
    Path(zone): Path<String>,
) -> AgentResult<Json<OkResponse>> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let mut conn = pdns_conn(&state).await?;
    conn.exec_drop("DELETE FROM records WHERE domain_id IN (SELECT id FROM domains WHERE name = ?)", (&zone,)).await?;
    // The zone's IPv6 choice goes with it.
    conn.exec_drop(
        "DELETE FROM domainmetadata WHERE kind = ? AND domain_id IN (SELECT id FROM domains WHERE name = ?)",
        (IPV6_META, &zone),
    )
    .await?;
    conn.exec_drop("DELETE FROM domains WHERE name = ?", (&zone,)).await?;
    zones_changed(&zone).await;
    Ok(Json(OkResponse::default()))
}

/// PowerDNS learns of a zone added to or removed from its database only when
/// its zone list refreshes (every 5 minutes). Until then a new zone answered
/// REFUSED, and its packet cache kept that answer: a certificate ordered right
/// after Add domain failed its validation, and the zone looked broken. Best
/// effort: the records are in the database either way.
async fn zones_changed(zone: &str) {
    let _ = exec::run("pdns_control", ["rediscover"]).await;
    let _ = exec::run("pdns_control", ["purge", &format!("{zone}$")]).await;
}

pub async fn sign_zone(Path(zone): Path<String>) -> AgentResult<Json<OkResponse>> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    if !is_valid_zone(&zone) {
        return Err(AgentError::Invalid("invalid zone".into()));
    }
    exec::run("pdnsutil", ["secure-zone", &zone]).await?;
    exec::run("pdnsutil", ["rectify-zone", &zone]).await?;
    Ok(Json(OkResponse::default()))
}

pub async fn list_records(
    State(state): State<AppState>,
    Path(zone): Path<String>,
) -> AgentResult<Json<Vec<RecordRow>>> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let mut conn = pdns_conn(&state).await?;
    // `pdnsutil rectify-zone` (run after `load-zone`) inserts "empty
    // non-terminal" rows with NULL type+content so PowerDNS can answer NXDOMAIN
    // vs NODATA correctly. These aren't user-managed records; skip them in the
    // SQL filter, and decode type/content as Option<String> so any future NULL
    // doesn't crash the whole list endpoint (which is what caused the panel's
    // DNS records page to render empty before this fix).
    //
    // Update 2026-05-21 (second iteration): zones imported via
    // `pdnsutil load-zone` from BIND files can also leave NULL in ttl, prio,
    // or disabled on real (type IS NOT NULL) records. The mysql_async row
    // decoder still panics on NULL for non-Option columns, so decode all
    // nullable PowerDNS columns as Option<_> and fall back to sane defaults
    // (panel insert convention: ttl=3600, prio=0, disabled=0).
    let rows: Vec<(
        u32,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<u32>,
        Option<u32>,
        Option<i8>,
    )> = conn
        .exec(
            "SELECT r.id, r.name, r.type, r.content, r.ttl, r.prio, r.disabled
             FROM records r JOIN domains d ON d.id = r.domain_id
             WHERE d.name = ? AND r.type IS NOT NULL
             ORDER BY r.name, r.type",
            (&zone,),
        )
        .await?;
    Ok(Json(
        rows.into_iter()
            .filter_map(|(id, name, ty, content, ttl, prio, disabled)| {
                Some(RecordRow {
                    id,
                    name: name.unwrap_or_default(),
                    r#type: ty?,
                    content: content.unwrap_or_default(),
                    ttl: ttl.unwrap_or(3600),
                    prio: prio.unwrap_or(0),
                    disabled: disabled.unwrap_or(0) != 0,
                })
            })
            .collect(),
    ))
}

pub async fn create_record(
    State(state): State<AppState>,
    Path(zone): Path<String>,
    Json(req): Json<CreateRecord>,
) -> AgentResult<Json<RecordRow>> {
    create_record_inner(&state, zone, req).await.map(Json)
}

/// Programmatic counterpart to `create_record` for in-agent callers.
pub(crate) async fn create_record_inner(
    state: &AppState,
    zone: String,
    req: CreateRecord,
) -> AgentResult<RecordRow> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let mut conn = pdns_conn(state).await?;
    let domain_id: u32 = conn
        .exec_first("SELECT id FROM domains WHERE name = ?", (&zone,))
        .await?
        .ok_or(AgentError::NotFound)?;
    // Dot boundary: "fooexample.com" is a label inside example.com, not the
    // zone itself.
    let raw = req.name.trim().trim_end_matches('.').to_lowercase();
    let name = if raw == "@" || raw.is_empty() {
        zone.clone()
    } else if raw == zone || raw.ends_with(&format!(".{zone}")) {
        raw
    } else {
        format!("{raw}.{zone}")
    };
    let rtype = req.r#type.to_uppercase();
    if !is_valid_rtype(&rtype) {
        return Err(AgentError::Invalid("unsupported record type".into()));
    }
    check_cname_rules(&mut conn, domain_id, &zone, &name, &rtype, None).await?;
    // The very same record is not added twice: an RRset holds each record
    // once. The IPv6 switch adds a site's AAAA with its A record (below), and
    // the panel then puts back the A and the AAAA a replaced site had.
    let same: Option<(u32, Option<u32>, Option<i8>)> = conn
        .exec_first(
            "SELECT id, ttl, disabled FROM records \
             WHERE domain_id = ? AND name = ? AND type = ? AND content = ? AND COALESCE(prio, 0) = ? LIMIT 1",
            (domain_id, &name, &rtype, &req.content, req.prio),
        )
        .await?;
    if let Some((id, ttl, disabled)) = same {
        return Ok(RecordRow {
            id,
            name,
            r#type: rtype,
            content: req.content,
            ttl: ttl.unwrap_or(req.ttl),
            prio: req.prio,
            disabled: disabled.unwrap_or(0) != 0,
        });
    }
    conn.exec_drop(
        "INSERT INTO records (domain_id, name, type, content, ttl, prio, disabled) VALUES (?, ?, ?, ?, ?, ?, 0)",
        (domain_id, &name, &rtype, &req.content, req.ttl, req.prio),
    )
    .await?;
    let id: u32 = conn
        .exec_first("SELECT LAST_INSERT_ID()", ())
        .await?
        .unwrap_or(0);
    // An A record that sends the name to this server, in a zone with IPv6
    // on, brings the AAAA that on means. The panel creates a new site's A
    // record here: the site gets its AAAA whether or not a certificate is
    // ordered (the certificate preflight adds it too). Never fails the
    // record itself.
    if rtype == "A" {
        if let Err(e) = follow_ipv6(state, &mut conn, domain_id, &zone, &name, &req.content).await {
            tracing::warn!(zone = %zone, name = %name, error = %e, "AAAA not added next to the new A record");
        }
    }
    Ok(RecordRow {
        id,
        name,
        r#type: rtype,
        content: req.content,
        ttl: req.ttl,
        prio: req.prio,
        disabled: false,
    })
}

pub async fn update_record(
    State(state): State<AppState>,
    Path(id): Path<u32>,
    Json(req): Json<UpdateRecord>,
) -> AgentResult<Json<OkResponse>> {
    let mut conn = pdns_conn(&state).await?;
    // Validate everything before writing anything: a rejected field must not
    // leave the other fields half-applied.
    let current: Option<(String, String, u32, String)> = conn
        .exec_first(
            "SELECT r.type, r.name, r.domain_id, d.name
               FROM records r
               JOIN domains d ON r.domain_id = d.id
              WHERE r.id = ?",
            (id,),
        )
        .await?;
    let (current_type, current_name, domain_id, zone) = current.ok_or(AgentError::NotFound)?;
    let current_type = current_type.to_uppercase();
    let zone = zone.to_lowercase().trim_end_matches('.').to_string();

    // A zone without its SOA stops resolving, so an SOA keeps its type and its
    // place at the apex, and nothing else becomes a second SOA. The edit form
    // once had no SOA option and silently saved an SOA as an A record.
    let new_type = match req.r#type.as_deref().map(|t| t.trim().to_uppercase()) {
        Some(t) if t != current_type => {
            if !is_valid_rtype(&t) {
                return Err(AgentError::Invalid("unsupported record type".into()));
            }
            if current_type == "SOA" || t == "SOA" {
                return Err(AgentError::Invalid(
                    "an SOA record cannot change type, and no other record can become one".into(),
                ));
            }
            Some(t)
        }
        _ => None,
    };
    // The zone comes from THIS record, so the name is normalised against it
    // ("mail" → "mail.example.com", "@" → "example.com") and a mistyped name
    // can't move the record into a different zone.
    let new_name = req.name.as_deref().map(|raw| {
        let trimmed = raw.trim().trim_end_matches('.').to_lowercase();
        if trimmed == "@" || trimmed.is_empty() {
            zone.clone()
        } else if trimmed == zone || trimmed.ends_with(&format!(".{zone}")) {
            trimmed
        } else {
            format!("{trimmed}.{zone}")
        }
    });
    if current_type == "SOA" && new_name.as_deref().is_some_and(|n| n != zone) {
        return Err(AgentError::Invalid(
            "the SOA record must stay at the zone apex".into(),
        ));
    }

    if new_type.is_some() || new_name.is_some() {
        let final_name = new_name.clone().unwrap_or_else(|| current_name.to_lowercase());
        let final_type = new_type.clone().unwrap_or_else(|| current_type.clone());
        check_cname_rules(&mut conn, domain_id, &zone, &final_name, &final_type, Some(id)).await?;
    }

    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    if let Some(content) = req.content {
        tx.exec_drop("UPDATE records SET content = ? WHERE id = ?", (content, id))
            .await?;
    }
    if let Some(ttl) = req.ttl {
        tx.exec_drop("UPDATE records SET ttl = ? WHERE id = ?", (ttl, id))
            .await?;
    }
    if let Some(disabled) = req.disabled {
        tx.exec_drop(
            "UPDATE records SET disabled = ? WHERE id = ?",
            (i8::from(disabled), id),
        )
        .await?;
    }
    if let Some(prio) = req.prio {
        tx.exec_drop("UPDATE records SET prio = ? WHERE id = ?", (prio, id))
            .await?;
    }
    if let Some(name) = new_name {
        tx.exec_drop("UPDATE records SET name = ? WHERE id = ?", (name, id))
            .await?;
    }
    if let Some(rtype) = new_type {
        tx.exec_drop("UPDATE records SET type = ? WHERE id = ?", (rtype, id))
            .await?;
    }
    tx.commit().await?;
    Ok(Json(OkResponse::default()))
}

pub async fn delete_record(
    State(state): State<AppState>,
    Path(id): Path<u32>,
) -> AgentResult<Json<OkResponse>> {
    let mut conn = pdns_conn(&state).await?;
    conn.exec_drop("DELETE FROM records WHERE id = ?", (id,))
        .await?;
    Ok(Json(OkResponse::default()))
}

pub(crate) fn is_valid_zone(s: &str) -> bool {
    let re = regex::Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$").unwrap();
    re.is_match(s)
}

fn is_valid_rtype(s: &str) -> bool {
    matches!(
        s,
        "A" | "AAAA" | "CNAME" | "MX" | "TXT" | "NS" | "SOA" | "SRV" | "CAA" | "PTR" | "TLSA"
    )
}

// ---------------------------------------------------------------------------
// ACME pre-flight helpers
//
// These let SSL issuance flows (sites.rs, ssl.rs) do the right thing before
// calling Let's Encrypt:
//   1. If the parent zone is in the panel's PowerDNS, auto-upsert the A/AAAA
//      record for the subdomain so the operator doesn't have to.
//   2. Verify public DNS for the name actually points at this server. If not,
//      fail fast with a clear message instead of letting ACME return its
//      generic NXDOMAIN error after a 60s wait.
// ---------------------------------------------------------------------------

/// Find the longest panel-managed zone that's a suffix of `domain`.
/// E.g. for `foo.bar.example.com` returns `example.com` if that's the only
/// matching zone, or `bar.example.com` if both exist (longest match wins).
pub(crate) async fn find_enclosing_zone(
    state: &AppState,
    domain: &str,
) -> Option<(String, u32)> {
    let mut conn = pdns_conn(state).await.ok()?;
    let mut name = domain.trim_end_matches('.').to_lowercase();
    loop {
        let id: Option<u32> = conn
            .exec_first("SELECT id FROM domains WHERE name = ?", (&name,))
            .await
            .ok()
            .flatten();
        if let Some(id) = id {
            return Some((name, id));
        }
        match name.find('.') {
            Some(i) if i + 1 < name.len() => name = name[i + 1..].to_string(),
            _ => return None,
        }
    }
}

/// Make `fqdn` (in `zone`) answer with this server only: one A record with
/// `ipv4`, no CNAME, and the AAAA the zone's IPv6 choice gives it. For the
/// panel's hostname, which the operator explicitly wants here. The old path
/// only added an A, so an existing A to another server stayed next to it
/// (two answers, part of the visits going elsewhere) and a CNAME or an old
/// AAAA kept pointing away. `ipv6s` are this server's own IPv6 addresses.
/// With IPv6 on the name gets one AAAA, for the server's address in effect;
/// switched off it keeps none; in a zone that only counts as off its AAAA
/// for this server stays. Returns what changed, for the task log.
pub(crate) async fn point_name_here(
    state: &AppState,
    zone: &str,
    fqdn: &str,
    ipv4: &str,
    ipv6s: &[String],
) -> AgentResult<Vec<String>> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let fqdn = fqdn.trim_end_matches('.').to_lowercase();
    let facts = crate::server_ip::ipv6_facts(&state.panel_db, &state.config.panel_host).await;
    let mut own_v6 = facts.own();
    own_v6.extend(ipv6s.iter().filter(|a| !own_v6.contains(a)).cloned().collect::<Vec<_>>());
    let mut conn = pdns_conn(state).await?;
    let zone_id: u32 = conn
        .exec_first("SELECT id FROM domains WHERE name = ?", (&zone,))
        .await?
        .ok_or(AgentError::NotFound)?;
    let stored = stored_ipv6(&mut conn, zone_id).await?;
    let records = zone_records(&mut conn, zone_id).await?;
    let ipv6_on = ipv6_enabled(stored, &zone, &records, &own_v6);
    // On without an address, or off without the operator's say: this
    // server's own AAAA stay, none is added.
    let keep_own = (ipv6_on && facts.address().is_none()) || (!ipv6_on && !removes_ipv6(stored));
    let target = facts.address().filter(|_| ipv6_on);
    let mut log = Vec::new();
    let mut has_a = false;
    let mut has_aaaa = false;
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    for r in records.iter().filter(|r| r.name == fqdn) {
        let keep = match r.rtype.as_str() {
            "A" => r.content == ipv4,
            "AAAA" if keep_own => is_own_ip(&r.content, &own_v6),
            "AAAA" => !has_aaaa && target.as_deref().is_some_and(|t| same_ip(&r.content, t)),
            "CNAME" => false,
            _ => continue,
        };
        if keep {
            has_a |= r.rtype == "A";
            has_aaaa |= r.rtype == "AAAA";
            if r.disabled {
                tx.exec_drop("UPDATE records SET disabled = 0 WHERE id = ?", (r.id,)).await?;
            }
            continue;
        }
        tx.exec_drop("DELETE FROM records WHERE id = ?", (r.id,)).await?;
        let why = if r.rtype == "AAAA" && !ipv6_on && is_own_ip(&r.content, &own_v6) {
            format!("IPv6 is off for {zone} (switch it on on the domain's page to keep it)")
        } else {
            "the panel's name must point here".to_string()
        };
        log.push(format!("removed {} {fqdn} -> {}: {why}", r.rtype, r.content));
    }
    if has_a {
        log.push(format!("A {fqdn} -> {ipv4} already present"));
    } else {
        insert_record(&mut tx, zone_id, &fqdn, "A", ipv4, 0).await?;
        log.push(format!("added A {fqdn} -> {ipv4}"));
    }
    if let Some(v6) = target.as_deref() {
        if has_aaaa {
            log.push(format!("AAAA {fqdn} -> {v6} already present"));
        } else {
            insert_record(&mut tx, zone_id, &fqdn, "AAAA", v6, 0).await?;
            log.push(format!("added AAAA {fqdn} -> {v6}: IPv6 is on for {zone}"));
        }
    }
    tx.commit().await?;
    Ok(log)
}

/// Upsert a record by (name, type). Smaller variant of `upsert_single` for
/// callers that don't want to track changes in a ReconcileResp.
async fn upsert_record_basic(
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    name: &str,
    rtype: &str,
    content: &str,
) -> AgentResult<()> {
    if rtype != "CNAME" && cname_at(conn, domain_id, name).await? {
        tracing::warn!(name, rtype, "not adding a record next to a CNAME");
        return Ok(());
    }
    let existing: Option<u32> = conn
        .exec_first(
            "SELECT id FROM records WHERE domain_id = ? AND name = ? AND type = ? LIMIT 1",
            (domain_id, name, rtype),
        )
        .await?;
    match existing {
        Some(id) => {
            conn.exec_drop(
                "UPDATE records SET content = ?, ttl = 3600, disabled = 0 WHERE id = ?",
                (content, id),
            )
            .await?;
        }
        None => {
            insert_record(conn, domain_id, name, rtype, content, 0).await?;
        }
    }
    Ok(())
}

/// If `domain`'s enclosing zone lives in the panel's PowerDNS DB, upsert
/// A/AAAA records pointing at this server. Returns `Ok(true)` when records
/// were written, `Ok(false)` when the zone is external (caller-managed DNS).
/// What `ensure_subdomain_records` did for a name.
pub(crate) enum SubdomainRecords {
    Written,
    /// No panel-managed zone encloses the name.
    ExternalZone,
    /// The name is a managed zone's apex (create_zone / reconcile own it).
    ZoneApex,
    NoServerIp,
    /// An A record already sends the name to other address(es).
    PointsElsewhere(String),
    IsCname,
}

pub(crate) async fn ensure_subdomain_records(
    state: &AppState,
    domain: &str,
) -> AgentResult<SubdomainRecords> {
    let domain_norm = domain.trim_end_matches('.').to_lowercase();
    let Some((zone_name, zone_id)) = find_enclosing_zone(state, &domain_norm).await else {
        return Ok(SubdomainRecords::ExternalZone);
    };
    if domain_norm == zone_name {
        return Ok(SubdomainRecords::ZoneApex);
    }
    let own = own_addrs(state).await;
    let v4 = own.v4.clone();
    let v6 = own.v6.clone();
    if v4.is_none() && v6.is_none() {
        return Ok(SubdomainRecords::NoServerIp);
    }
    let mut conn = pdns_conn(state).await?;
    if cname_at(&mut conn, zone_id, &domain_norm).await? {
        return Ok(SubdomainRecords::IsCname);
    }
    // A name the operator pointed at another host stays that way: issuing a
    // cert here used to rewrite its A record to this server.
    let existing_a: Vec<String> = conn
        .exec(
            "SELECT content FROM records WHERE domain_id = ? AND name = ? AND type = 'A' AND disabled = 0",
            (zone_id, &domain_norm),
        )
        .await?;
    if !existing_a.is_empty() && !existing_a.iter().any(|ip| Some(ip) == v4.as_ref()) {
        return Ok(SubdomainRecords::PointsElsewhere(existing_a.join(", ")));
    }
    if let Some(ip) = &v4 {
        upsert_record_basic(&mut conn, zone_id, &domain_norm, "A", ip).await?;
    }
    // The AAAA as the zone's IPv6 choice has it: with IPv6 on the name gets
    // one for this server, unless an AAAA of the operator points elsewhere;
    // with IPv6 off none is added. Nothing is removed here: certificate
    // renewals run this too, and must not change a zone by themselves.
    if let Some(ip6) = &v6 {
        let stored = stored_ipv6(&mut conn, zone_id).await?;
        let records = zone_records(&mut conn, zone_id).await?;
        if ipv6_enabled(stored, &zone_name, &records, &own.own_v6) {
            let mut plan = Ipv6Plan::default();
            plan_name(&mut plan, &domain_norm, &records, ip6, &own);
            apply_ipv6(&mut conn, zone_id, &plan, Some(ip6)).await?;
        }
    }
    Ok(SubdomainRecords::Written)
}

/// Run `dig +short @1.1.1.1 <domain> <rtype>` and return the parsed answers.
/// Skips the local resolver to avoid stale NXDOMAIN cache after the user
/// just added a record at their DNS provider.
///
/// When the name is a CNAME (e.g. `www -> apex`), `dig +short A` returns the
/// CNAME target first, then the final A. Filter to the requested IP family so
/// the error log shows clean IPs only — otherwise the operator sees nonsense
/// like `A=["example.com", "203.0.113.10"]` and can't tell why preflight
/// failed.
async fn dig_public(domain: &str, rtype: &str) -> Vec<String> {
    // Try 1.1.1.1 first; if it returns nothing, fall back to 8.8.8.8 and 9.9.9.9
    // in turn before giving up. Each attempt gets +tries=2 +time=4 so a single
    // dropped UDP packet doesn't sink the whole preflight (the old +tries=1
    // +time=3 caused false negatives that flipped the row to "failed" and made
    // operators chase ghost DNS problems). Also helps when one resolver still
    // has a stale NXDOMAIN cached from before the zone existed.
    for resolver in ["@1.1.1.1", "@8.8.8.8", "@9.9.9.9"] {
        let res = crate::exec::run(
            "dig",
            ["+short", "+time=4", "+tries=2", resolver, domain, rtype],
        )
        .await;
        let Ok(out) = res else { continue };
        let want_v4 = rtype.eq_ignore_ascii_case("A");
        let parsed: Vec<String> = out
            .stdout
            .lines()
            .filter_map(|l| {
                let s = l.trim().trim_end_matches('.');
                if s.is_empty() {
                    return None;
                }
                match s.parse::<std::net::IpAddr>() {
                    Ok(std::net::IpAddr::V4(_)) if want_v4 => Some(s.to_string()),
                    Ok(std::net::IpAddr::V6(_)) if !want_v4 => Some(s.to_string()),
                    _ => None,
                }
            })
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    Vec::new()
}

/// Verify public DNS for `domain` resolves to one of this server's IPs.
/// Returns a human-readable error suitable for surfacing in the task log
/// if the lookup fails or the records point elsewhere.
pub(crate) async fn verify_public_dns(
    state: &AppState,
    domain: &str,
) -> Result<(), String> {
    check_public_dns(state, domain).await.map(|_| ())
}

/// `verify_public_dns`, plus a warning for the task log when the name
/// reaches this server but something about its records can still make the
/// certificate order fail.
async fn check_public_dns(state: &AppState, domain: &str) -> Result<Option<String>, String> {
    let facts_v4 = crate::server_ip::ipv4_facts(&state.config.panel_host).await;
    let expected_v4 = facts_v4.address();
    let facts_v6 = crate::server_ip::ipv6_facts(&state.panel_db, &state.config.panel_host).await;
    let expected_v6 = facts_v6.address().or_else(|| facts_v6.published.clone());
    let own_v6 = ipv6_reaching(&facts_v6);
    let v4_resolved = dig_public(domain, "A").await;
    let v6_resolved = dig_public(domain, "AAAA").await;
    judge_public_dns(
        domain,
        &v4_resolved,
        &v6_resolved,
        expected_v4.as_deref(),
        expected_v6.as_deref(),
        &facts_v4.reaching(),
        &own_v6,
        &state.config.panel_host,
    )
}

/// Every IPv6 address a name may carry and still reach this server: the
/// one records get first (the preflight suggests it), the ones on its
/// interfaces (nginx listens on all of them), the one chosen, and the panel
/// hostname's AAAA.
fn ipv6_reaching(facts: &crate::server_ip::Ipv6Facts) -> Vec<String> {
    let mut own: Vec<String> = Vec::new();
    let all = facts
        .address()
        .into_iter()
        .chain(facts.own())
        .chain(facts.published.clone());
    for ip in all {
        if !own.contains(&ip) {
            own.push(ip);
        }
    }
    own
}

/// What the certificate preflight makes of a name's public A and AAAA
/// records. Err: the name does not reach this server. Ok(Some(warning)): it
/// does, but an AAAA record points somewhere else. Let's Encrypt validates
/// over IPv6 first when a name has an AAAA and only falls back to IPv4 when
/// nothing answers there, so with another machine at that address the order
/// fails although the A record is right. Only a warning, not a refusal: with
/// a dead address behind the AAAA the order does succeed over IPv4, and
/// certificates that renew that way today must keep renewing.
///
/// `own_v4` is every IPv4 address that reaches this server
/// (`Ipv4Facts::reaching`), `expected_v4` the one the panel writes into
/// records. Only that one used to pass, and it was the panel hostname's
/// address even with a proxy in front of the panel: a name pointing straight
/// at this server was refused.
#[allow(clippy::too_many_arguments)]
fn judge_public_dns(
    domain: &str,
    v4_resolved: &[String],
    v6_resolved: &[String],
    expected_v4: Option<&str>,
    expected_v6: Option<&str>,
    own_v4: &[String],
    own_v6: &[String],
    panel_host: &str,
) -> Result<Option<String>, String> {
    if v4_resolved.is_empty() && v6_resolved.is_empty() {
        return Err(format!(
            "no public A or AAAA record for {domain} (queried 1.1.1.1). \
             Add an A record at the authoritative DNS provider for the parent \
             zone, pointing to {}, then retry SSL.",
            expected_v4.or(expected_v6).unwrap_or(panel_host)
        ));
    }

    let v4_match = v4_resolved.iter().any(|got| own_v4.contains(got));
    let v6_match = v6_resolved.iter().any(|got| own_v6.contains(got));

    if !v4_match && !v6_match {
        return Err(format!(
            "public DNS for {domain} resolves to A={v4_resolved:?} AAAA={v6_resolved:?} \
             but this server is A={expected_v4:?} AAAA={expected_v6:?}. \
             Update the record at your DNS provider before retrying."
        ));
    }
    if !v6_resolved.is_empty() && !v6_match {
        return Ok(Some(format!(
            "{domain} has an AAAA record ({}) that is not an address of this server. \
             Let's Encrypt checks over IPv6 first when a name has one: if another machine \
             answers there, the order fails. Remove that AAAA record{}.",
            v6_resolved.join(", "),
            match own_v6.first() {
                Some(v6) => format!(", or point it at {v6}"),
                None => String::new(),
            }
        )));
    }
    Ok(None)
}

/// Is this A or AAAA content one of this server's addresses?
fn is_own_address(content: &str, own_v4: &[String], own_v6: &[String]) -> bool {
    match content.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => own_v4.contains(&ip.to_string()),
        Ok(std::net::IpAddr::V6(ip)) => own_v6.contains(&ip.to_string()),
        Err(_) => false,
    }
}

/// Symmetric to `ensure_subdomain_records`. When a site is deleted and the
/// parent zone is panel-managed, drop the auto-created A/AAAA so the public
/// record disappears too — otherwise nslookup keeps returning a stale IP for
/// a hostname that no longer routes anywhere on this VPS.
///
/// Never deletes the apex (some other site/feature may still need it) and
/// never touches records when the parent zone is external. Returns the
/// number of rows removed (0 when nothing matched, which is a no-op success).
///
/// Only records that point at this server go. `ensure_subdomain_records`
/// leaves a name alone that the operator pointed at another host; deleting
/// the leftover site here used to remove that A record too and take the
/// other host's name out of DNS.
///
/// MX-target guard: if any MX record in the same zone has this hostname as
/// its content (e.g. zone `foo.com` has `MX 10 mail.foo.com` and the caller
/// is trying to clean up `mail.foo.com`), the deletion is skipped entirely.
/// Without this, deleting a site that happens to share the name of an active
/// mail tenant's MX target (the `mail.foo.com → port 8082` Roundcube experiment
/// pattern) would silently wipe the A record the MX relies on, breaking mail
/// delivery for an unrelated feature. PowerDNS stores MX content as the bare
/// target hostname (priority lives in the `prio` column), so direct equality
/// is the right check.
pub(crate) async fn cleanup_subdomain_records(
    state: &AppState,
    domain: &str,
) -> AgentResult<u64> {
    let domain_norm = domain.trim_end_matches('.').to_lowercase();
    let Some((zone_name, zone_id)) = find_enclosing_zone(state, &domain_norm).await else {
        return Ok(0);
    };
    if domain_norm == zone_name {
        return Ok(0);
    }
    let mut conn = pdns_conn(state).await?;
    let mx_target: Option<u32> = conn
        .exec_first(
            "SELECT id FROM records \
             WHERE domain_id = ? AND type = 'MX' AND content = ? LIMIT 1",
            (zone_id, &domain_norm),
        )
        .await?;
    if mx_target.is_some() {
        tracing::info!(
            domain = %domain_norm,
            zone = %zone_name,
            "skipping A/AAAA cleanup: name is still an active MX target in this zone"
        );
        return Ok(0);
    }
    // Also the address the panel hostname resolves to when that is not this
    // server's own: records written before the two were told apart carry it.
    let own_v4 = crate::server_ip::ipv4_facts(&state.config.panel_host)
        .await
        .reaching();
    let own_v6 = ipv6_reaching(
        &crate::server_ip::ipv6_facts(&state.panel_db, &state.config.panel_host).await,
    );
    let rows: Vec<(u64, Option<String>)> = conn
        .exec(
            "SELECT id, content FROM records \
             WHERE domain_id = ? AND name = ? AND type IN ('A', 'AAAA')",
            (zone_id, &domain_norm),
        )
        .await?;
    let mut removed = 0;
    for (id, content) in rows {
        if is_own_address(content.as_deref().unwrap_or(""), &own_v4, &own_v6) {
            conn.exec_drop("DELETE FROM records WHERE id = ?", (id,)).await?;
            removed += conn.affected_rows();
        }
    }
    Ok(removed)
}

/// One-call orchestrator for SSL issuance paths: auto-create records when we
/// own DNS, then verify public DNS regardless. Logs progress to the task.
pub(crate) async fn preflight_acme_dns(
    state: &AppState,
    domain: &str,
    task: &crate::ipc::tasks::TaskHandle,
) -> Result<(), String> {
    match ensure_subdomain_records(state, domain).await {
        Ok(SubdomainRecords::Written) => task.log(format!(
            "preflight: A/AAAA for {domain} point at this server in the panel-managed zone"
        )),
        Ok(SubdomainRecords::ExternalZone) => task.log(format!(
            "preflight: {domain} is not in a panel-managed zone; its DNS is managed elsewhere"
        )),
        Ok(SubdomainRecords::ZoneApex) => task.log(format!(
            "preflight: {domain} is the apex of a panel-managed zone; its records come from the zone itself"
        )),
        Ok(SubdomainRecords::NoServerIp) => task.log(format!(
            "preflight: could not work out this server's IP, so no record was written for {domain}"
        )),
        Ok(SubdomainRecords::PointsElsewhere(ips)) => task.log(format!(
            "preflight: {domain} already points at {ips}, not at this server; left unchanged. \
             Point it here on the zone page if this server should serve it"
        )),
        Ok(SubdomainRecords::IsCname) => task.log(format!(
            "preflight: {domain} is a CNAME; no A/AAAA record was added next to it"
        )),
        Err(e) => task.log(format!(
            "preflight: warning, could not write {domain} record to PowerDNS: {e}"
        )),
    }
    if let Some(warning) = check_public_dns(state, domain).await? {
        task.log(format!("preflight: warning, {warning}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// IPv6 per zone
//
// Each zone has IPv6 on or off. On: the apex, www, the name servers in the
// zone, mail.<zone> and every name an A record sends to this server have an
// AAAA for the server's IPv6 address, and the zone's SPF record has its
// `ip6:` term. Off: no AAAA of the zone names this server and the SPF record
// has no `ip6:` term for it. An AAAA that points elsewhere is the operator's
// and is never touched, and only this server's `ip6:` term comes and goes:
// the rest of an SPF record stays as the operator wrote it.
// ---------------------------------------------------------------------------

/// The domainmetadata kind that holds a zone's IPv6 choice, `on` or `off`.
/// PowerDNS leaves kinds that start with X- to whoever writes them. The
/// choice lives with the zone: in the same database and transaction as its
/// records, readable without the panel, and gone with the zone.
const IPV6_META: &str = "X-VPS-PANEL-IPV6";

/// What to do when there is no IPv6 address to publish.
pub(crate) const SET_ADDRESS: &str =
    "Choose this server's IPv6 address under Settings > DNS & SSL > IPv6.";

/// One record of a zone, as the IPv6 planning reads it. Names lowercase,
/// without the trailing dot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ZoneRec {
    pub id: u64,
    pub name: String,
    pub rtype: String,
    pub content: String,
    pub disabled: bool,
}

/// This server's addresses, as the record writers need them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct OwnAddrs {
    /// The IPv4 address A records get (`server_ip::resolve_ipv4`).
    pub v4: Option<String>,
    /// The IPv6 address AAAA records and `ip6:` get
    /// (`server_ip::Ipv6Facts::address`).
    pub v6: Option<String>,
    /// Every IPv6 address of this server (`Ipv6Facts::own`).
    pub own_v6: Vec<String>,
    /// Every IPv4 address of this server: an A record with one of these
    /// points here.
    pub own_v4: Vec<String>,
}

/// One record IPv6 on means for a zone, and whether it is there now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Ipv6Record {
    pub name: String,
    #[serde(rename = "type")]
    pub rtype: &'static str,
    pub content: String,
    pub present: bool,
}

/// What switching a zone's IPv6 on or off changes (`plan_ipv6`).
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Ipv6Plan {
    /// Names that get an AAAA for the server's address.
    pub add: Vec<String>,
    /// AAAA records of this server set to the address and enabled: (id, name).
    pub update: Vec<(u64, String)>,
    /// AAAA records of this server taken out: (id, name, content).
    pub remove: Vec<(u64, String, String)>,
    /// SPF records rewritten: (id, new content).
    pub spf: Vec<(u64, String)>,
    /// Names whose AAAA is right already.
    pub unchanged: Vec<String>,
    /// Names IPv6 on leaves alone, and why, as sentences.
    pub skipped: Vec<String>,
    /// What IPv6 on means for the zone, and whether each record is there.
    pub records: Vec<Ipv6Record>,
}

fn same_ip(a: &str, b: &str) -> bool {
    match (a.trim().parse::<std::net::IpAddr>(), b.trim().parse::<std::net::IpAddr>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn is_own_ip(content: &str, own: &[String]) -> bool {
    own.iter().any(|o| same_ip(content, o))
}

/// Does the zone have IPv6 on? A stored choice decides. A zone without one
/// (every zone from before the choice existed) counts as on when an AAAA at
/// its apex names this server, so that it keeps what it has.
pub(crate) fn ipv6_enabled(
    stored: Option<bool>,
    zone: &str,
    records: &[ZoneRec],
    own_v6: &[String],
) -> bool {
    stored.unwrap_or_else(|| {
        records.iter().any(|r| {
            r.rtype == "AAAA" && r.name == zone && !r.disabled && is_own_ip(&r.content, own_v6)
        })
    })
}

/// The names IPv6 on gives an AAAA: every name an A record sends to this
/// server (the apex, www, mail.<zone> and the name servers as create_zone
/// writes them, sites, apps, the panel hostname), mail.<zone> of a mail
/// domain, and every name with an AAAA for this server already. A name with
/// no A record at all gets none: it would exist over IPv6 only. On a server
/// without IPv4 the apex, www and the name servers in the zone count all
/// the same.
fn ipv6_names(
    zone: &str,
    ns: [&str; 2],
    has_mail: bool,
    records: &[ZoneRec],
    own: &OwnAddrs,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if own.v4.is_none() {
        names.push(zone.to_string());
        names.push(format!("www.{zone}"));
        for host in ns.into_iter().filter(|host| ns_in_zone(host, zone)) {
            if !names.iter().any(|n| n == host) {
                names.push(host.to_string());
            }
        }
    }
    if has_mail && !names.contains(&format!("mail.{zone}")) {
        names.push(format!("mail.{zone}"));
    }
    for r in records {
        let here = match r.rtype.as_str() {
            "A" => !r.disabled && is_own_ip(&r.content, &own.own_v4),
            "AAAA" => is_own_ip(&r.content, &own.own_v6),
            _ => false,
        };
        if here && !names.contains(&r.name) {
            names.push(r.name.clone());
        }
    }
    names
}

/// What IPv6 on means for one name: one AAAA for `target`, enabled. Left
/// alone: a CNAME, a name whose A records send it elsewhere, and a name
/// with an AAAA that points elsewhere and none for this server (two answers
/// would send part of the visits to the wrong machine).
pub(crate) fn plan_name(
    plan: &mut Ipv6Plan,
    name: &str,
    records: &[ZoneRec],
    target: &str,
    own: &OwnAddrs,
) {
    let at: Vec<&ZoneRec> = records.iter().filter(|r| r.name == name).collect();
    if at.iter().any(|r| r.rtype == "CNAME") {
        return;
    }
    let a: Vec<&str> = at
        .iter()
        .filter(|r| r.rtype == "A" && !r.disabled)
        .map(|r| r.content.as_str())
        .collect();
    if !a.is_empty() && !a.iter().any(|c| is_own_ip(c, &own.own_v4)) {
        plan.skipped.push(format!(
            "{name} points at {} over IPv4, not at this server, so it gets no AAAA record.",
            a.join(", ")
        ));
        return;
    }
    let (mine, foreign): (Vec<&ZoneRec>, Vec<&ZoneRec>) = at
        .iter()
        .filter(|r| r.rtype == "AAAA")
        .partition(|r| is_own_ip(&r.content, &own.own_v6));
    let keep = mine
        .iter()
        .find(|r| same_ip(&r.content, target) && !r.disabled)
        .or_else(|| mine.iter().find(|r| same_ip(&r.content, target)))
        .or_else(|| mine.first());
    let present = match keep {
        Some(k) => {
            let right = same_ip(&k.content, target) && !k.disabled;
            if right {
                plan.unchanged.push(name.to_string());
            } else {
                plan.update.push((k.id, name.to_string()));
            }
            for other in mine.iter().filter(|r| r.id != k.id) {
                plan.remove.push((other.id, name.to_string(), other.content.clone()));
            }
            right
        }
        None if !foreign.is_empty() => {
            plan.skipped.push(format!(
                "{name} has an AAAA record for {}, which is not this server: it is left as it is, and none for this server is added next to it.",
                foreign.iter().map(|r| r.content.as_str()).collect::<Vec<_>>().join(", ")
            ));
            return;
        }
        None => {
            plan.add.push(name.to_string());
            false
        }
    };
    plan.records.push(Ipv6Record {
        name: name.to_string(),
        rtype: "AAAA",
        content: target.to_string(),
        present,
    });
}

/// What switching the zone's IPv6 `on` or off changes, from its records as
/// they are. `records` of the plan always says what on means, for the
/// panel. `spf`: also edit the `ip6:` term of the apex SPF record (reconcile
/// writes a mail domain's SPF record whole instead).
pub(crate) fn plan_ipv6(
    zone: &str,
    ns: [&str; 2],
    has_mail: bool,
    records: &[ZoneRec],
    on: bool,
    own: &OwnAddrs,
    spf: bool,
) -> Ipv6Plan {
    let mut what_on = Ipv6Plan::default();
    match own.v6.as_deref() {
        Some(target) => {
            for name in ipv6_names(zone, ns, has_mail, records, own) {
                plan_name(&mut what_on, &name, records, target, own);
            }
        }
        // No address to name: the records of this server there are.
        None => {
            what_on.records = records
                .iter()
                .filter(|r| r.rtype == "AAAA" && is_own_ip(&r.content, &own.own_v6))
                .map(|r| Ipv6Record {
                    name: r.name.clone(),
                    rtype: "AAAA",
                    content: r.content.clone(),
                    present: !r.disabled,
                })
                .collect();
        }
    }

    let mut plan = Ipv6Plan::default();
    let spf_records = records
        .iter()
        .filter(|r| r.rtype == "TXT" && r.name == zone && txt_has_prefix(&r.content, "\"v=spf1"));
    for r in spf_records {
        let with = own.v6.as_deref().map(|t| spf_with_ip6(&r.content, t, &own.own_v6));
        if let (Some(t), Some(with)) = (own.v6.as_deref(), &with) {
            if !what_on.records.iter().any(|x| x.rtype == "TXT") {
                what_on.records.push(Ipv6Record {
                    name: zone.to_string(),
                    rtype: "TXT",
                    content: with.clone().unwrap_or_else(|| r.content.clone()),
                    present: spf_names_ip6(&r.content, t),
                });
            }
            if with.is_none() {
                what_on.skipped.push(format!(
                    "The SPF record of {zone} could not be read, so its ip6: term is not changed."
                ));
            }
        }
        let new = if on {
            with.flatten()
        } else {
            spf_without_ip6(&r.content, &own.own_v6)
        };
        if let Some(new) = new.filter(|new| spf && *new != r.content) {
            plan.spf.push((r.id, new));
        }
    }

    if on {
        plan.add = std::mem::take(&mut what_on.add);
        plan.update = std::mem::take(&mut what_on.update);
        plan.remove = std::mem::take(&mut what_on.remove);
        plan.unchanged = std::mem::take(&mut what_on.unchanged);
    } else {
        plan.remove = records
            .iter()
            .filter(|r| r.rtype == "AAAA" && is_own_ip(&r.content, &own.own_v6))
            .map(|r| (r.id, r.name.clone(), r.content.clone()))
            .collect();
    }
    plan.skipped = what_on.skipped;
    plan.records = what_on.records;
    plan
}

/// A TXT record's text: its quoted strings put together (as receivers read
/// a record longer than 255 bytes), or the content as it is when it is not
/// quoted; and whether it was quoted. None for content with escapes, which
/// is left alone.
fn txt_text(content: &str) -> Option<(String, bool)> {
    let c = content.trim();
    if !c.starts_with('"') {
        return (!c.contains(['"', '\\'])).then(|| (c.to_string(), false));
    }
    let mut text = String::new();
    let mut rest = c;
    while !rest.is_empty() {
        let inner = rest.strip_prefix('"')?;
        let end = inner.find('"')?;
        let chunk = &inner[..end];
        if chunk.contains('\\') {
            return None;
        }
        text.push_str(chunk);
        rest = inner[end + 1..].trim_start();
    }
    Some((text, true))
}

/// TXT content for `text`: quoted, in strings of at most 255 bytes, when the
/// record was quoted; as it is otherwise.
fn txt_content(text: &str, quoted: bool) -> String {
    if !quoted {
        return text.to_string();
    }
    let mut parts: Vec<String> = vec![String::new()];
    for ch in text.chars() {
        if parts.last().is_some_and(|p| p.len() + ch.len_utf8() > 255) {
            parts.push(String::new());
        }
        if let Some(p) = parts.last_mut() {
            p.push(ch);
        }
    }
    parts
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The SPF qualifier and the rest of a term.
fn spf_unqualified(term: &str) -> &str {
    term.strip_prefix(['+', '-', '~', '?']).unwrap_or(term)
}

/// An `ip6:` term that names exactly one of `own` and lets it send:
/// `ip6:a`, `+ip6:a`, `ip6:a/128`. A range, or a term that refuses the
/// address, is the operator's.
fn own_ip6_term(term: &str, own: &[String]) -> bool {
    let t = term.strip_prefix('+').unwrap_or(term);
    let Some(arg) = t.get(..4).filter(|p| p.eq_ignore_ascii_case("ip6:")).and_then(|_| t.get(4..)) else {
        return false;
    };
    is_own_ip(arg.strip_suffix("/128").unwrap_or(arg), own)
}

fn spf_terms(content: &str) -> Option<(Vec<String>, bool)> {
    let (text, quoted) = txt_text(content)?;
    Some((text.split_whitespace().map(str::to_string).collect(), quoted))
}

/// The SPF record with `ip6:<target>` in it, and no other `ip6:` term for
/// an address of this server (`own`). The term goes where the one it
/// replaces was, else after the last ip4: or ip6: term, and before `all`.
/// Everything else stays as it is. None when the record cannot be read.
pub(crate) fn spf_with_ip6(content: &str, target: &str, own: &[String]) -> Option<String> {
    let (terms, quoted) = spf_terms(content)?;
    let mut out: Vec<String> = Vec::new();
    let mut have = false;
    let mut replaced_at: Option<usize> = None;
    for t in &terms {
        if own_ip6_term(t, own) || own_ip6_term(t, &[target.to_string()]) {
            if !have && own_ip6_term(t, &[target.to_string()]) {
                have = true;
                out.push(t.clone());
            } else {
                replaced_at.get_or_insert(out.len());
            }
            continue;
        }
        out.push(t.clone());
    }
    if !have {
        let after_ip = out
            .iter()
            .rposition(|t| {
                let t = spf_unqualified(t).to_ascii_lowercase();
                t.starts_with("ip4:") || t.starts_with("ip6:")
            })
            .map(|i| i + 1);
        let all = out
            .iter()
            .position(|t| spf_unqualified(t).eq_ignore_ascii_case("all"));
        let mut at = replaced_at.or(after_ip).unwrap_or(out.len());
        if let Some(all) = all {
            at = at.min(all);
        }
        out.insert(at.max(1).min(out.len()), format!("ip6:{target}"));
    }
    Some(if out == terms {
        content.to_string()
    } else {
        txt_content(&out.join(" "), quoted)
    })
}

/// The SPF record without an `ip6:` term for any address of this server.
/// None when the record cannot be read.
pub(crate) fn spf_without_ip6(content: &str, own: &[String]) -> Option<String> {
    let (terms, quoted) = spf_terms(content)?;
    let out: Vec<String> = terms.iter().filter(|t| !own_ip6_term(t, own)).cloned().collect();
    Some(if out == terms {
        content.to_string()
    } else {
        txt_content(&out.join(" "), quoted)
    })
}

/// Does the SPF record let `addr` send by an `ip6:` term of its own?
pub(crate) fn spf_names_ip6(content: &str, addr: &str) -> bool {
    spf_terms(content).is_some_and(|(terms, _)| terms.iter().any(|t| own_ip6_term(t, &[addr.to_string()])))
}

pub(crate) async fn zone_records<Q: Queryable>(q: &mut Q, domain_id: u32) -> AgentResult<Vec<ZoneRec>> {
    // NULL columns: see list_records.
    #[allow(clippy::type_complexity)]
    let rows: Vec<(u64, Option<String>, Option<String>, Option<String>, Option<i8>)> = q
        .exec(
            "SELECT id, name, type, content, disabled FROM records \
             WHERE domain_id = ? AND type IN ('A', 'AAAA', 'CNAME', 'TXT') ORDER BY name, id",
            (domain_id,),
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, name, rtype, content, disabled)| {
            Some(ZoneRec {
                id,
                name: name?.trim_end_matches('.').to_lowercase(),
                rtype: rtype?.to_uppercase(),
                content: content.unwrap_or_default(),
                disabled: disabled.unwrap_or(0) != 0,
            })
        })
        .collect())
}

fn parse_choice(content: &str) -> Option<bool> {
    match content.trim() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// The zone's stored IPv6 choice; None when it has none.
pub(crate) async fn stored_ipv6<Q: Queryable>(q: &mut Q, domain_id: u32) -> AgentResult<Option<bool>> {
    let content: Option<Option<String>> = q
        .exec_first(
            "SELECT content FROM domainmetadata WHERE domain_id = ? AND kind = ? ORDER BY id DESC LIMIT 1",
            (domain_id, IPV6_META),
        )
        .await?;
    Ok(content.flatten().and_then(|c| parse_choice(&c)))
}

async fn store_ipv6<Q: Queryable>(q: &mut Q, domain_id: u32, on: bool) -> AgentResult<()> {
    q.exec_drop(
        "DELETE FROM domainmetadata WHERE domain_id = ? AND kind = ?",
        (domain_id, IPV6_META),
    )
    .await?;
    q.exec_drop(
        "INSERT INTO domainmetadata (domain_id, kind, content) VALUES (?, ?, ?)",
        (domain_id, IPV6_META, if on { "on" } else { "off" }),
    )
    .await?;
    Ok(())
}

/// Is IPv6 on for this zone (`ipv6_enabled`), and the stored choice.
pub(crate) async fn zone_ipv6_on<Q: Queryable>(
    q: &mut Q,
    domain_id: u32,
    zone: &str,
    own_v6: &[String],
) -> AgentResult<(bool, Option<bool>)> {
    let stored = stored_ipv6(q, domain_id).await?;
    let records = zone_records(q, domain_id).await?;
    Ok((ipv6_enabled(stored, zone, &records, own_v6), stored))
}

/// A writer that is not the switch itself removes IPv6 records only from a
/// zone switched off by the operator. A zone that merely counts as off
/// (no stored choice, no AAAA at its apex) keeps what it has: the update
/// must not change existing zones, and a mail domain whose SPF record lost
/// its `ip6:` term this way would keep sending over IPv6 until the mail
/// routing is built again, and fail SPF meanwhile.
pub(crate) fn removes_ipv6(stored: Option<bool>) -> bool {
    stored == Some(false)
}

/// The address of the first `ip6:` term of the SPF record that names this
/// server (`own`), to keep it where a writer must not remove it.
pub(crate) fn spf_own_ip6(content: &str, own: &[String]) -> Option<String> {
    let (terms, _) = spf_terms(content)?;
    terms.iter().find(|t| own_ip6_term(t, own)).and_then(|t| {
        let t = t.strip_prefix('+').unwrap_or(t);
        let arg = t.get(4..)?;
        crate::server_ip::parse_ipv6(arg.strip_suffix("/128").unwrap_or(arg))
    })
}

pub(crate) async fn apply_ipv6<Q: Queryable>(
    q: &mut Q,
    domain_id: u32,
    plan: &Ipv6Plan,
    target: Option<&str>,
) -> AgentResult<()> {
    for (id, _, _) in &plan.remove {
        q.exec_drop("DELETE FROM records WHERE id = ?", (id,)).await?;
    }
    if let Some(target) = target {
        for (id, _) in &plan.update {
            q.exec_drop(
                "UPDATE records SET content = ?, disabled = 0 WHERE id = ?",
                (target, id),
            )
            .await?;
        }
        for name in &plan.add {
            insert_record(q, domain_id, name, "AAAA", target, 0).await?;
        }
    }
    for (id, content) in &plan.spf {
        q.exec_drop("UPDATE records SET content = ? WHERE id = ?", (content, id))
            .await?;
    }
    Ok(())
}

/// `mail.<zone>`'s AAAA as IPv6 `on` or off has it, for a mail domain's
/// records (mail.rs): on gives it the one for this server, off takes this
/// server's away.
pub(crate) async fn mail_host_ipv6<Q: Queryable>(
    q: &mut Q,
    domain_id: u32,
    zone: &str,
    on: bool,
    own: &OwnAddrs,
) -> AgentResult<()> {
    let records = zone_records(q, domain_id).await?;
    let host = format!("mail.{zone}");
    let mut plan = Ipv6Plan::default();
    match (on, own.v6.as_deref()) {
        (true, Some(target)) => plan_name(&mut plan, &host, &records, target, own),
        (true, None) => {}
        (false, _) => {
            plan.remove = records
                .iter()
                .filter(|r| r.name == host && r.rtype == "AAAA" && is_own_ip(&r.content, &own.own_v6))
                .map(|r| (r.id, r.name.clone(), r.content.clone()))
                .collect();
        }
    }
    apply_ipv6(q, domain_id, &plan, own.v6.as_deref()).await
}

/// After an A record for `name` was created: when it points at this server
/// and the zone has IPv6 on, the name gets its AAAA (`plan_name`).
async fn follow_ipv6(
    state: &AppState,
    conn: &mut mysql_async::Conn,
    domain_id: u32,
    zone: &str,
    name: &str,
    content: &str,
) -> AgentResult<()> {
    let own = own_addrs(state).await;
    let Some(target) = own.v6.as_deref() else {
        return Ok(());
    };
    if !is_own_ip(content, &own.own_v4) {
        return Ok(());
    }
    let stored = stored_ipv6(conn, domain_id).await?;
    let records = zone_records(conn, domain_id).await?;
    if !ipv6_enabled(stored, zone, &records, &own.own_v6) {
        return Ok(());
    }
    let mut plan = Ipv6Plan::default();
    plan_name(&mut plan, name, &records, target, &own);
    apply_ipv6(conn, domain_id, &plan, Some(target)).await
}

/// This server's addresses, for the record writers.
pub(crate) async fn own_addrs(state: &AppState) -> OwnAddrs {
    let (facts6, facts4) = tokio::join!(
        crate::server_ip::ipv6_facts(&state.panel_db, &state.config.panel_host),
        crate::server_ip::ipv4_facts(&state.config.panel_host),
    );
    own_addrs_from(&facts6, &facts4)
}

pub(crate) fn own_addrs_from(
    facts6: &crate::server_ip::Ipv6Facts,
    facts4: &crate::server_ip::Ipv4Facts,
) -> OwnAddrs {
    let v4 = facts4.address();
    let mut own_v4: Vec<String> = facts4.interfaces.iter().map(|(_, a)| a.clone()).collect();
    if let Some(a) = &v4 {
        if !own_v4.contains(a) {
            own_v4.push(a.clone());
        }
    }
    OwnAddrs {
        v4,
        v6: facts6.address(),
        own_v6: facts6.own(),
        own_v4,
    }
}

/// This server's IPv6 addresses without looking the panel hostname up:
/// enough to tell which zones have IPv6 on.
pub(crate) async fn own_ipv6s_quick(panel_db: &crate::db::PanelDb) -> Vec<String> {
    crate::server_ip::Ipv6Facts {
        on_interfaces: crate::server_ip::ipv6s_on_interfaces().await,
        setting: crate::server_ip::ipv6_setting(panel_db),
        ..Default::default()
    }
    .own()
}

/// One zone's IPv6, for lists and counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoneIpv6 {
    pub enabled: bool,
    pub stored: Option<bool>,
    /// It has an AAAA record that names this server.
    pub own_aaaa: bool,
}

/// Every zone's IPv6 state, in three queries.
async fn ipv6_states_on<Q: Queryable>(
    q: &mut Q,
    own_v6: &[String],
) -> AgentResult<BTreeMap<String, ZoneIpv6>> {
    let zones: Vec<(u32, String)> = q.query("SELECT id, name FROM domains").await?;
    let meta: Vec<(u32, Option<String>)> = q
        .exec(
            "SELECT domain_id, content FROM domainmetadata WHERE kind = ? ORDER BY id",
            (IPV6_META,),
        )
        .await?;
    #[allow(clippy::type_complexity)]
    let aaaa: Vec<(Option<u32>, Option<String>, Option<String>, Option<i8>)> = q
        .query("SELECT domain_id, name, content, disabled FROM records WHERE type = 'AAAA'")
        .await?;
    let mut out = BTreeMap::new();
    for (id, name) in zones {
        let name = name.trim_end_matches('.').to_lowercase();
        let stored = meta
            .iter()
            .filter(|(d, _)| *d == id)
            .filter_map(|(_, c)| c.as_deref().and_then(parse_choice))
            .last();
        let records: Vec<ZoneRec> = aaaa
            .iter()
            .filter(|(d, _, _, _)| *d == Some(id))
            .map(|(_, n, c, dis)| ZoneRec {
                id: 0,
                name: n.clone().unwrap_or_default().trim_end_matches('.').to_lowercase(),
                rtype: "AAAA".into(),
                content: c.clone().unwrap_or_default(),
                disabled: dis.unwrap_or(0) != 0,
            })
            .collect();
        let state = ZoneIpv6 {
            enabled: ipv6_enabled(stored, &name, &records, own_v6),
            stored,
            own_aaaa: records.iter().any(|r| is_own_ip(&r.content, own_v6)),
        };
        out.insert(name, state);
    }
    Ok(out)
}

/// A connection to the pdns database that never creates it: None on a
/// server where it does not exist yet.
async fn pdns_existing(state: &AppState) -> AgentResult<Option<mysql_async::Conn>> {
    let mut conn = state.mariadb.pool().get_conn().await?;
    match conn.query_drop(format!("USE `{PDNS_DB}`")).await {
        Ok(()) => Ok(Some(conn)),
        Err(e) if is_unknown_database(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Every zone's IPv6 state; empty without a pdns database.
pub(crate) async fn zone_ipv6_states(
    state: &AppState,
    own_v6: &[String],
) -> AgentResult<BTreeMap<String, ZoneIpv6>> {
    match pdns_existing(state).await? {
        Some(mut conn) => ipv6_states_on(&mut conn, own_v6).await,
        None => Ok(BTreeMap::new()),
    }
}

/// Is there an AAAA for `addr` in any zone? For the one-time step at start
/// (ipv6.rs); None when that cannot be told (MariaDB is not reachable).
pub(crate) async fn any_aaaa_for(state: &AppState, addrs: &[String]) -> Option<bool> {
    let mut conn = match pdns_existing(state).await {
        Ok(Some(conn)) => conn,
        Ok(None) => return Some(false),
        Err(_) => return None,
    };
    let rows: Vec<Option<String>> = match conn
        .query("SELECT content FROM records WHERE type = 'AAAA' AND COALESCE(disabled, 0) = 0")
        .await
    {
        Ok(rows) => rows,
        // No records table: no zones.
        Err(mysql_async::Error::Server(mysql_async::ServerError { code: 1146, .. })) => {
            return Some(false)
        }
        Err(_) => return None,
    };
    Some(rows.iter().flatten().any(|c| is_own_ip(c, addrs)))
}

/// The zones whose stored choice is IPv6 off. Outgoing mail holds their
/// mail domains to IPv4 at once (mail_ip.rs), without waiting for public
/// DNS to show their SPF record without `ip6:`.
pub(crate) async fn zones_stored_off(state: &AppState) -> AgentResult<BTreeSet<String>> {
    let Some(mut conn) = pdns_existing(state).await? else {
        return Ok(BTreeSet::new());
    };
    let rows: Vec<(String, Option<String>)> = conn
        .exec(
            "SELECT d.name, m.content FROM domainmetadata m JOIN domains d ON d.id = m.domain_id \
             WHERE m.kind = ? ORDER BY m.id",
            (IPV6_META,),
        )
        .await?;
    let mut last: BTreeMap<String, Option<bool>> = BTreeMap::new();
    for (name, content) in rows {
        last.insert(
            name.trim_end_matches('.').to_lowercase(),
            content.as_deref().and_then(parse_choice),
        );
    }
    Ok(last
        .into_iter()
        .filter(|(_, on)| *on == Some(false))
        .map(|(name, _)| name)
        .collect())
}

/// One zone's IPv6, for its page.
pub(crate) struct ZoneIpv6View {
    pub zone: String,
    pub enabled: bool,
    pub has_mail: bool,
    /// The name servers of the zone that are in it.
    pub in_zone_ns: Vec<String>,
    /// What on means for the zone.
    pub plan: Ipv6Plan,
}

async fn domain_id_of<Q: Queryable>(q: &mut Q, zone: &str) -> AgentResult<u32> {
    q.exec_first("SELECT id FROM domains WHERE name = ?", (zone,))
        .await?
        .ok_or(AgentError::NotFound)
}

fn in_zone_ns(zone: &str, ns: &(String, String)) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for host in [&ns.0, &ns.1] {
        if ns_in_zone(host, zone) && !out.contains(host) {
            out.push(host.clone());
        }
    }
    out
}

pub(crate) async fn zone_ipv6_view(
    state: &AppState,
    zone: &str,
    own: &OwnAddrs,
) -> AgentResult<ZoneIpv6View> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let mut conn = pdns_conn(state).await?;
    let id = domain_id_of(&mut conn, &zone).await?;
    let ns = ns_pair_for(&zone, &state.panel_db);
    let has_mail = mail_domain_exists(&mut conn, &zone).await;
    let stored = stored_ipv6(&mut conn, id).await?;
    let records = zone_records(&mut conn, id).await?;
    let enabled = ipv6_enabled(stored, &zone, &records, &own.own_v6);
    let plan = plan_ipv6(&zone, [&ns.0, &ns.1], has_mail, &records, true, own, true);
    Ok(ZoneIpv6View {
        in_zone_ns: in_zone_ns(&zone, &ns),
        zone,
        enabled,
        has_mail,
        plan,
    })
}

/// Switch the zone's IPv6 on or off: its records change and the choice is
/// stored, in one transaction. Like every other record change here, nothing
/// else happens to the zone (no SOA serial bump, no rectify).
pub(crate) async fn set_zone_ipv6(
    state: &AppState,
    zone: &str,
    on: bool,
    own: &OwnAddrs,
) -> AgentResult<Ipv6Plan> {
    let zone = zone.trim_end_matches('.').to_lowercase();
    let ns = ns_pair_for(&zone, &state.panel_db);
    let mut conn = pdns_conn(state).await?;
    let id = domain_id_of(&mut conn, &zone).await?;
    let has_mail = mail_domain_exists(&mut conn, &zone).await;
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    let records = zone_records(&mut tx, id).await?;
    let plan = plan_ipv6(&zone, [&ns.0, &ns.1], has_mail, &records, on, own, true);
    apply_ipv6(&mut tx, id, &plan, own.v6.as_deref()).await?;
    store_ipv6(&mut tx, id, on).await?;
    tx.commit().await?;
    Ok(plan)
}

/// Give the zones in `zones` (those with IPv6 on) what on means for
/// `own.v6`, in one transaction: their AAAA records and `ip6:` terms for the
/// old address (which `own.own_v6` holds) move to the new one. `write` runs
/// before the commit, and nothing is changed when it fails; `unwrite` takes
/// it back when the commit itself fails. Returns how many zones changed.
pub(crate) async fn move_zones_ipv6(
    state: &AppState,
    zones: &[String],
    own: &OwnAddrs,
    write: impl FnOnce() -> AgentResult<()>,
    unwrite: impl FnOnce(),
) -> AgentResult<usize> {
    let mut conn = pdns_conn(state).await?;
    let mut tx = conn.start_transaction(mysql_async::TxOpts::default()).await?;
    let mut changed = 0;
    for zone in zones {
        let Some(id) = tx
            .exec_first::<u32, _, _>("SELECT id FROM domains WHERE name = ?", (zone,))
            .await?
        else {
            continue;
        };
        let ns = ns_pair_for(zone, &state.panel_db);
        let has_mail = mail_domain_exists(&mut tx, zone).await;
        let records = zone_records(&mut tx, id).await?;
        let plan = plan_ipv6(zone, [&ns.0, &ns.1], has_mail, &records, true, own, true);
        if !plan.add.is_empty() || !plan.update.is_empty() || !plan.remove.is_empty() || !plan.spf.is_empty() {
            changed += 1;
        }
        apply_ipv6(&mut tx, id, &plan, own.v6.as_deref()).await?;
        store_ipv6(&mut tx, id, true).await?;
    }
    write()?;
    if let Err(e) = tx.commit().await {
        unwrite();
        return Err(e.into());
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::{
        format_spf, ipv6_enabled, is_own_address, judge_public_dns, plan_ipv6, removes_ipv6,
        spf_names_ip6, spf_own_ip6, spf_with_ip6, spf_without_ip6, txt_content, txt_has_prefix,
        txt_text, Ipv6Plan, OwnAddrs, ZoneRec,
    };

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_cert_preflight_wants_the_name_here_and_warns_about_a_stray_aaaa() {
        let v4 = "198.51.100.127";
        let own6 = list(&["2001:db8:1::1", "2001:db8:1::2"]);
        let own4 = list(&[v4]);
        let judge = |a: &[&str], aaaa: &[&str]| {
            judge_public_dns(
                "shop.example.com",
                &list(a),
                &list(aaaa),
                Some(v4),
                Some("2001:db8:1::1"),
                &own4,
                &own6,
                "panel.example.com",
            )
        };
        assert_eq!(judge(&[v4], &[]), Ok(None));
        assert_eq!(judge(&[v4], &["2001:db8:1::1"]), Ok(None));
        // Any address of this server will do: nginx listens on all of them.
        assert_eq!(judge(&[], &["2001:db8:1::2"]), Ok(None));
        assert!(judge(&[], &[]).unwrap_err().contains("no public A or AAAA record"));
        assert!(judge(&["203.0.113.50"], &[]).unwrap_err().contains("but this server is"));
        assert!(judge(&["203.0.113.50"], &["2001:db8:ffff::1"]).is_err());
        // The A record is right, an old AAAA still points at another machine.
        let warning = judge(&[v4], &["2001:db8:ffff::1"]).unwrap().unwrap();
        assert!(warning.contains("AAAA record (2001:db8:ffff::1)"), "{warning}");
        assert!(warning.contains("or point it at 2001:db8:1::1"), "{warning}");
    }

    #[test]
    fn the_cert_preflight_takes_every_address_that_reaches_this_server() {
        // The panel hostname is behind a proxy (104.16.1.1); the server's own
        // address is 198.51.100.127, with a second one next to it.
        let own4 = list(&["198.51.100.127", "203.0.113.9", "104.16.1.1"]);
        let judge = |a: &[&str]| {
            judge_public_dns(
                "shop.example.com",
                &list(a),
                &[],
                Some("198.51.100.127"),
                None,
                &own4,
                &[],
                "panel.example.com",
            )
        };
        // A name pointing straight at this server: refused while only the
        // panel hostname's address counted.
        assert_eq!(judge(&["198.51.100.127"]), Ok(None));
        assert_eq!(judge(&["203.0.113.9"]), Ok(None));
        // A name behind the same proxy as the panel passed before, and still does.
        assert_eq!(judge(&["104.16.1.1"]), Ok(None));
        let refused = judge(&["192.0.2.50"]).unwrap_err();
        assert!(refused.contains("but this server is A=Some(\"198.51.100.127\")"), "{refused}");
        assert!(judge(&[]).unwrap_err().contains("pointing to 198.51.100.127"));
    }

    #[test]
    fn only_records_that_point_here_are_this_servers() {
        let v4 = list(&["198.51.100.127", "10.0.0.5"]);
        let v6 = list(&["2001:db8:1::1"]);
        assert!(is_own_address("198.51.100.127", &v4, &v6));
        assert!(is_own_address(" 2001:DB8:1:0::1 ", &v4, &v6));
        assert!(!is_own_address("203.0.113.50", &v4, &v6));
        assert!(!is_own_address("2001:db8:ffff::1", &v4, &v6));
        assert!(!is_own_address("", &v4, &v6));
        assert!(!is_own_address("198.51.100.127", &[], &[]));
    }

    #[test]
    fn spf_names_each_address_the_server_has() {
        assert_eq!(format_spf(Some("198.51.100.127"), None), "\"v=spf1 mx ip4:198.51.100.127 -all\"");
        assert_eq!(
            format_spf(Some("198.51.100.127"), Some("2001:db8::1")),
            "\"v=spf1 mx ip4:198.51.100.127 ip6:2001:db8::1 -all\""
        );
        assert_eq!(format_spf(None, None), "\"v=spf1 mx -all\"");
    }

    #[test]
    fn a_txt_record_is_recognised_with_or_without_its_quote() {
        assert!(txt_has_prefix("\"v=spf1 mx -all\"", "\"v=spf1"));
        assert!(txt_has_prefix("v=spf1 include:_spf.example.net ~all", "\"v=spf1"));
        assert!(!txt_has_prefix("\"google-site-verification=abc\"", "\"v=spf1"));
        assert!(!txt_has_prefix("\"v=DMARC1; p=none\"", "\"v=DKIM1"));
    }

    const V4: &str = "198.51.100.127";
    const V6: &str = "2001:db8:1::1";
    /// Another address of this server.
    const V6B: &str = "2001:db8:1::2";
    const FOREIGN6: &str = "2001:db8:ffff::1";

    fn own() -> OwnAddrs {
        OwnAddrs {
            v4: Some(V4.into()),
            v6: Some(V6.into()),
            own_v6: vec![V6.into(), V6B.into()],
            own_v4: vec![V4.into()],
        }
    }

    /// A zone as create_zone writes it, with `extra` (name, type, content).
    fn zone(extra: &[(&str, &str, &str)], with_v6: bool, spf: Option<&str>) -> Vec<ZoneRec> {
        let mut rows: Vec<(String, String, String)> = vec![];
        for name in ["example.com", "www.example.com", "mail.example.com", "ns1.example.com", "ns2.example.com"] {
            rows.push((name.into(), "A".into(), V4.into()));
            if with_v6 {
                rows.push((name.into(), "AAAA".into(), V6.into()));
            }
        }
        if let Some(spf) = spf {
            rows.push(("example.com".into(), "TXT".into(), spf.into()));
        }
        rows.push(("example.com".into(), "TXT".into(), "\"google-site-verification=abc\"".into()));
        for (n, t, c) in extra {
            rows.push((n.to_string(), t.to_string(), c.to_string()));
        }
        rows.into_iter()
            .enumerate()
            .map(|(i, (name, rtype, content))| ZoneRec { id: i as u64 + 1, name, rtype, content, disabled: false })
            .collect()
    }

    const NS: [&str; 2] = ["ns1.example.com", "ns2.example.com"];

    fn names(plan: &Ipv6Plan) -> Vec<&str> {
        plan.add.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_zone_without_a_stored_choice_keeps_what_its_apex_has() {
        let own = own().own_v6;
        // From before the choice existed, written while IPv6 was published.
        assert!(ipv6_enabled(None, "example.com", &zone(&[], true, None), &own));
        // Without IPv6 records, or with an AAAA for another machine at the apex.
        assert!(!ipv6_enabled(None, "example.com", &zone(&[], false, None), &own));
        let foreign = zone(&[("example.com", "AAAA", FOREIGN6)], false, None);
        assert!(!ipv6_enabled(None, "example.com", &foreign, &own));
        // Another address of this server counts, in any spelling.
        let other = zone(&[("example.com", "AAAA", "2001:DB8:1:0::2")], false, None);
        assert!(ipv6_enabled(None, "example.com", &other, &own));
        // Only the apex decides; a disabled record does not count.
        let sub = zone(&[("shop.example.com", "AAAA", V6)], false, None);
        assert!(!ipv6_enabled(None, "example.com", &sub, &own));
        let mut disabled = zone(&[("example.com", "AAAA", V6)], false, None);
        disabled.last_mut().unwrap().disabled = true;
        assert!(!ipv6_enabled(None, "example.com", &disabled, &own));
        // A stored choice wins either way.
        assert!(!ipv6_enabled(Some(false), "example.com", &zone(&[], true, None), &own));
        assert!(ipv6_enabled(Some(true), "example.com", &zone(&[], false, None), &own));
        // Interfaces that could not be read: off, and then nothing is ours to remove.
        assert!(!ipv6_enabled(None, "example.com", &zone(&[], true, None), &[]));
    }

    #[test]
    fn on_gives_the_standard_names_the_name_servers_and_every_site_here_an_aaaa() {
        let recs = zone(
            &[
                ("shop.example.com", "A", V4),
                ("panel.example.com", "A", V4),
                ("blog.example.com", "A", "203.0.113.50"),
                ("docs.example.com", "CNAME", "example.github.io"),
                ("old.example.com", "A", "203.0.113.50"),
            ],
            false,
            None,
        );
        let plan = plan_ipv6("example.com", NS, false, &recs, true, &own(), true);
        assert_eq!(
            names(&plan),
            vec![
                "example.com",
                "www.example.com",
                "mail.example.com",
                "ns1.example.com",
                "ns2.example.com",
                "shop.example.com",
                "panel.example.com",
            ]
        );
        assert!(plan.remove.is_empty() && plan.update.is_empty() && plan.spf.is_empty());
        // What on means, for the panel: the same names, none there yet.
        assert_eq!(plan.records.len(), 7);
        assert!(plan.records.iter().all(|r| r.rtype == "AAAA" && r.content == V6 && !r.present));
        // A name pointing elsewhere over IPv4 is not even a candidate; a
        // CNAME is left alone silently.
        assert!(!names(&plan).contains(&"blog.example.com"));
        assert!(!plan.skipped.iter().any(|s| s.contains("docs.example.com")));

        // Name servers in another zone get nothing here.
        let shared = plan_ipv6("example.com", ["ns1.example.net", "ns2.example.net"], false, &recs, true, &own(), true);
        assert!(!names(&shared).contains(&"ns1.example.net"));
        // Still listed: ns1.example.com has its A here.
        assert!(names(&shared).contains(&"ns1.example.com"));

        // www pointing at another host over IPv4 gets no AAAA; nor does a
        // name with no A record at all (it would exist over IPv6 only).
        let mut moved = zone(&[], false, None);
        moved.iter_mut().find(|r| r.name == "www.example.com" && r.rtype == "A").unwrap().content = "203.0.113.50".into();
        moved.retain(|r| r.name != "ns2.example.com");
        let plan = plan_ipv6("example.com", NS, false, &moved, true, &own(), true);
        assert!(!names(&plan).contains(&"www.example.com"));
        assert!(!names(&plan).contains(&"ns2.example.com"));
        // A mail domain's mail host whose A points elsewhere: said so.
        moved.iter_mut().find(|r| r.name == "mail.example.com" && r.rtype == "A").unwrap().content = "203.0.113.50".into();
        let plan = plan_ipv6("example.com", NS, true, &moved, true, &own(), true);
        assert!(!names(&plan).contains(&"mail.example.com"));
        assert!(plan.skipped.iter().any(|s| s.starts_with("mail.example.com points at 203.0.113.50 over IPv4")), "{:?}", plan.skipped);
        // A server without IPv4: the apex, www and the name servers all the same.
        let v6_only = OwnAddrs { v4: None, own_v4: vec![], ..own() };
        let bare: Vec<ZoneRec> = vec![];
        let plan = plan_ipv6("example.com", NS, false, &bare, true, &v6_only, true);
        assert_eq!(names(&plan), vec!["example.com", "www.example.com", "ns1.example.com", "ns2.example.com"]);

        // A zone that has it all already changes nothing.
        let done = plan_ipv6("example.com", NS, false, &zone(&[], true, None), true, &own(), true);
        assert!(done.add.is_empty() && done.update.is_empty() && done.remove.is_empty());
        assert_eq!(done.unchanged.len(), 5);
        assert!(done.records.iter().all(|r| r.present));
    }

    #[test]
    fn mail_host_follows_the_mail_records() {
        // No A for mail.<zone> and no mail domain: no AAAA either.
        let mut recs = zone(&[], false, None);
        recs.retain(|r| r.name != "mail.example.com");
        let plan = plan_ipv6("example.com", NS, false, &recs, true, &own(), true);
        assert!(!names(&plan).contains(&"mail.example.com"));
        // A mail domain: mail.<zone> gets its AAAA.
        let plan = plan_ipv6("example.com", NS, true, &recs, true, &own(), true);
        assert!(names(&plan).contains(&"mail.example.com"));
    }

    #[test]
    fn an_aaaa_that_points_elsewhere_is_never_touched() {
        let recs = zone(
            &[
                ("www.example.com", "AAAA", FOREIGN6),
                ("api.example.com", "A", V4),
                ("api.example.com", "AAAA", FOREIGN6),
                ("api.example.com", "AAAA", V6B),
            ],
            false,
            None,
        );
        let on = plan_ipv6("example.com", NS, false, &recs, true, &own(), true);
        // www keeps the operator's AAAA, and gets none of ours next to it.
        assert!(!names(&on).contains(&"www.example.com"));
        assert!(on.skipped.iter().any(|s| s.starts_with(&format!("www.example.com has an AAAA record for {FOREIGN6}"))));
        assert!(!on.records.iter().any(|r| r.name == "www.example.com"));
        // api has ours next to theirs: ours is moved to the address, theirs stays.
        let api_ours = recs.iter().find(|r| r.name == "api.example.com" && r.content == V6B).unwrap().id;
        assert_eq!(on.update, vec![(api_ours, "api.example.com".to_string())]);
        assert!(on.remove.is_empty());

        let off = plan_ipv6("example.com", NS, false, &recs, false, &own(), true);
        assert_eq!(off.remove.len(), 1);
        assert_eq!(off.remove[0].2, V6B);
        assert!(off.add.is_empty() && off.update.is_empty());
    }

    #[test]
    fn off_removes_every_aaaa_of_this_server_and_nothing_else() {
        let recs = zone(&[("shop.example.com", "AAAA", V6), ("ext.example.com", "AAAA", FOREIGN6)], true, None);
        let plan = plan_ipv6("example.com", NS, true, &recs, false, &own(), true);
        let removed: Vec<&str> = plan.remove.iter().map(|(_, n, _)| n.as_str()).collect();
        assert_eq!(
            removed,
            vec!["example.com", "www.example.com", "mail.example.com", "ns1.example.com", "ns2.example.com", "shop.example.com"]
        );
        assert!(plan.add.is_empty() && plan.update.is_empty() && plan.unchanged.is_empty());
        // The panel is still told what on would mean.
        assert!(plan.records.iter().any(|r| r.name == "shop.example.com" && r.present));
        // Off with no address in effect still knows this server's addresses.
        let no_v6 = OwnAddrs { v6: None, ..own() };
        let plan = plan_ipv6("example.com", NS, true, &recs, false, &no_v6, true);
        assert_eq!(plan.remove.len(), 6);
        // On with no address: nothing to do, and what is there is listed.
        let plan = plan_ipv6("example.com", NS, true, &zone(&[], false, None), true, &no_v6, true);
        assert_eq!(plan, Ipv6Plan::default());
    }

    #[test]
    fn duplicates_and_disabled_records_of_this_server_end_up_as_one() {
        let mut recs = zone(&[("example.com", "AAAA", V6B)], true, None);
        let www = recs.iter_mut().find(|r| r.name == "www.example.com" && r.rtype == "AAAA").unwrap();
        www.disabled = true;
        let www_id = www.id;
        let plan = plan_ipv6("example.com", NS, false, &recs, true, &own(), true);
        // Apex: V6 is there, V6B goes.
        assert!(plan.remove.iter().any(|(_, n, c)| n == "example.com" && c == V6B));
        // www: switched on again.
        assert!(plan.update.contains(&(www_id, "www.example.com".to_string())));
        assert!(plan.records.iter().any(|r| r.name == "www.example.com" && !r.present));
    }

    #[test]
    fn only_this_servers_ip6_term_comes_and_goes_in_a_hand_edited_spf_record() {
        let own6 = vec![V6.to_string(), V6B.to_string()];
        // The panel's own record.
        let panel = format_spf(Some(V4), None);
        let with = spf_with_ip6(&panel, V6, &own6).unwrap();
        assert_eq!(with, format_spf(Some(V4), Some(V6)));
        assert_eq!(spf_without_ip6(&with, &own6).unwrap(), panel);
        // Edited by hand: softfail, an include, another IPv6 range, a modifier.
        let hand = "\"v=spf1 mx include:_spf.google.com ip4:198.51.100.127 ip6:2001:db8:aaaa::/48 ~all exp=explain.example.com\"";
        let on = spf_with_ip6(hand, V6, &own6).unwrap();
        assert_eq!(
            on,
            "\"v=spf1 mx include:_spf.google.com ip4:198.51.100.127 ip6:2001:db8:aaaa::/48 ip6:2001:db8:1::1 ~all exp=explain.example.com\""
        );
        assert_eq!(spf_without_ip6(&on, &own6).unwrap(), hand);
        // Twice on, twice off: nothing more happens.
        assert_eq!(spf_with_ip6(&on, V6, &own6).unwrap(), on);
        assert_eq!(spf_without_ip6(hand, &own6).unwrap(), hand);
        // Without quotes, and without any ip term: before `all`.
        assert_eq!(spf_with_ip6("v=spf1 mx -all", V6, &own6).unwrap(), "v=spf1 mx ip6:2001:db8:1::1 -all");
        // Without `all`: at the end.
        assert_eq!(spf_with_ip6("\"v=spf1 mx\"", V6, &own6).unwrap(), "\"v=spf1 mx ip6:2001:db8:1::1\"");
        // The other address of this server is replaced in place; a /128 counts as it.
        let old = "\"v=spf1 ip6:2001:db8:1::2/128 mx -all\"";
        assert_eq!(spf_with_ip6(old, V6, &own6).unwrap(), "\"v=spf1 ip6:2001:db8:1::1 mx -all\"");
        assert_eq!(spf_without_ip6(old, &own6).unwrap(), "\"v=spf1 mx -all\"");
        // A term that refuses the address, or names a range, is the operator's.
        let refuses = "\"v=spf1 -ip6:2001:db8:1::1 ip6:2001:db8:1::/64 -all\"";
        assert_eq!(spf_without_ip6(refuses, &own6).unwrap(), refuses);
        assert!(!spf_names_ip6(refuses, V6));
        assert!(spf_names_ip6(&with, V6) && spf_names_ip6("v=spf1 +ip6:2001:DB8:1:0::1 -all", V6));
        // A record split into strings is read whole and written back in strings of at most 255 bytes.
        let split = "\"v=spf1 mx include:a.example \" \"include:b.example -all\"";
        assert_eq!(
            spf_with_ip6(split, V6, &own6).unwrap(),
            "\"v=spf1 mx include:a.example include:b.example ip6:2001:db8:1::1 -all\""
        );
        let long = format!("v=spf1 {} -all", (0..30).map(|i| format!("include:s{i}.example.com")).collect::<Vec<_>>().join(" "));
        let long_on = spf_with_ip6(&format!("\"{long}\""), V6, &own6).unwrap();
        let (text, quoted) = txt_text(&long_on).unwrap();
        assert!(quoted && text.contains("ip6:2001:db8:1::1 -all"), "{text}");
        assert!(long_on.split("\" \"").all(|part| part.trim_matches('"').len() <= 255), "{long_on}");
        assert_eq!(txt_content("a", true), "\"a\"");
        // Escapes are not guessed at: left alone.
        assert_eq!(spf_with_ip6("\"v=spf1 \\\"x\\\" -all\"", V6, &own6), None);
    }

    #[test]
    fn only_a_zone_switched_off_loses_records_to_writers_other_than_the_switch() {
        assert!(removes_ipv6(Some(false)));
        // Counts as off without a stored choice: it keeps what it has.
        assert!(!removes_ipv6(None) && !removes_ipv6(Some(true)));
        let own6 = vec![V6.to_string(), V6B.to_string()];
        // The term a writer keeps, in any spelling.
        assert_eq!(spf_own_ip6("\"v=spf1 mx ip6:2001:DB8:1:0::2/128 -all\"", &own6).as_deref(), Some(V6B));
        assert_eq!(spf_own_ip6("v=spf1 mx +ip6:2001:db8:1::1 -all", &own6).as_deref(), Some(V6));
        assert_eq!(spf_own_ip6("\"v=spf1 mx ip6:2001:db8:1::/64 -all\"", &own6), None);
        assert_eq!(spf_own_ip6("\"v=spf1 mx -all\"", &own6), None);
    }

    #[test]
    fn the_spf_record_follows_on_and_off_and_reconcile_can_leave_it_alone() {
        let hand = "\"v=spf1 mx include:_spf.google.com ~all\"";
        let recs = zone(&[], false, Some(hand));
        let spf_id = recs.iter().find(|r| r.content == hand).unwrap().id;
        let on = plan_ipv6("example.com", NS, true, &recs, true, &own(), true);
        assert_eq!(on.spf, vec![(spf_id, "\"v=spf1 mx include:_spf.google.com ip6:2001:db8:1::1 ~all\"".to_string())]);
        let txt = on.records.iter().find(|r| r.rtype == "TXT").unwrap();
        assert_eq!((txt.name.as_str(), txt.present), ("example.com", false));
        assert_eq!(txt.content, on.spf[0].1);
        // The verification TXT next to it is not touched.
        assert_eq!(on.spf.len(), 1);
        // Reconcile writes a mail domain's record whole: no edit planned.
        assert!(plan_ipv6("example.com", NS, true, &recs, true, &own(), false).spf.is_empty());

        let with = "\"v=spf1 mx include:_spf.google.com ip6:2001:db8:1::1 ~all\"";
        let recs = zone(&[], true, Some(with));
        let off = plan_ipv6("example.com", NS, true, &recs, false, &own(), true);
        assert_eq!(off.spf.len(), 1);
        assert_eq!(off.spf[0].1, hand);
        assert!(plan_ipv6("example.com", NS, true, &recs, true, &own(), true).spf.is_empty());
        // No SPF record: none is made.
        let plan = plan_ipv6("example.com", NS, true, &zone(&[], false, None), true, &own(), true);
        assert!(plan.spf.is_empty() && !plan.records.iter().any(|r| r.rtype == "TXT"));
    }

    #[test]
    fn a_new_address_moves_the_records_of_a_zone_that_has_ipv6_on() {
        // The zone names V6B, the old address; V6 is the new one.
        let mut recs = zone(
            &[("shop.example.com", "A", V4)],
            false,
            Some("\"v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::2 -all\""),
        );
        let mut next = 1000;
        for name in ["example.com", "www.example.com", "shop.example.com"] {
            next += 1;
            recs.push(ZoneRec { id: next, name: name.into(), rtype: "AAAA".into(), content: V6B.into(), disabled: false });
        }
        assert!(ipv6_enabled(None, "example.com", &recs, &own().own_v6));
        let plan = plan_ipv6("example.com", NS, true, &recs, true, &own(), true);
        let updated: Vec<&str> = plan.update.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(updated, vec!["example.com", "www.example.com", "shop.example.com"]);
        assert_eq!(plan.spf[0].1, "\"v=spf1 mx ip4:198.51.100.127 ip6:2001:db8:1::1 -all\"");
        // What had no AAAA yet gets one.
        assert!(names(&plan).contains(&"mail.example.com") && names(&plan).contains(&"ns1.example.com"));
    }
}

#[cfg(test)]
mod ns_pair_tests {
    use super::{ns_pair_view, GlueHost, ZoneNsFacts};

    fn pair(a: &str, b: &str) -> Option<(String, String)> {
        Some((a.to_string(), b.to_string()))
    }

    fn facts(name: &str, served: Option<&[&str]>, ipv6: bool) -> Option<ZoneNsFacts> {
        Some(ZoneNsFacts {
            name: name.to_string(),
            served_ns: served.map(|s| s.iter().map(|h| h.to_string()).collect()),
            ipv6,
        })
    }

    const V4: &str = "203.0.113.10";
    const V6: &str = "2001:db8::10";

    #[test]
    fn a_stored_pair_is_shared_mode_and_needs_no_glue_in_other_zones() {
        let view = ns_pair_view(
            pair("ns1.host.net", "ns2.host.net"),
            facts("example.com", Some(&["ns1.host.net", "ns2.host.net"]), false),
            Some(V4.into()),
            None,
        );
        assert_eq!(view.mode, "shared");
        assert_eq!(view.ns1.as_deref(), Some("ns1.host.net"));
        assert_eq!(view.ns2.as_deref(), Some("ns2.host.net"));
        let zone = view.zone.unwrap();
        assert!(zone.hosted_here);
        assert!(zone.glue.is_empty());
        assert_eq!(
            view.notes,
            vec![
                "Every zone uses ns1.host.net and ns2.host.net. Their own domain needs the child name servers, once.".to_string(),
                "Both names are this one server; there is no second name server.".to_string(),
            ]
        );
    }

    #[test]
    fn the_shared_pairs_own_domain_needs_its_glue() {
        let view = ns_pair_view(
            pair("ns1.host.net", "ns2.host.net"),
            facts("host.net", Some(&["ns1.host.net", "ns2.host.net"]), false),
            Some(V4.into()),
            None,
        );
        assert_eq!(view.zone.unwrap().glue.len(), 2);
    }

    #[test]
    fn without_a_pair_each_zone_gets_its_own_names_and_glue() {
        let view = ns_pair_view(
            None,
            facts("example.com", Some(&["ns1.example.com", "ns2.example.com"]), true),
            Some(V4.into()),
            Some(V6.into()),
        );
        assert_eq!(view.mode, "per_zone");
        assert_eq!(view.ns1.as_deref(), Some("ns1.example.com"));
        let zone = view.zone.unwrap();
        assert_eq!(
            zone.glue,
            vec![
                GlueHost { host: "ns1.example.com".into(), ipv4: Some(V4.into()), ipv6: Some(V6.into()) },
                GlueHost { host: "ns2.example.com".into(), ipv4: Some(V4.into()), ipv6: Some(V6.into()) },
            ]
        );
        assert_eq!(
            view.notes,
            vec![
                format!("Register ns1.example.com and ns2.example.com as child name servers at the registrar, both pointing at {V4}, before switching the domain's name servers."),
                format!("Give them the IPv6 address {V6} as well."),
                "Both names are this one server; there is no second name server.".to_string(),
            ]
        );
    }

    #[test]
    fn a_zone_with_ipv6_off_gets_no_ipv6_glue() {
        let view = ns_pair_view(None, facts("example.com", Some(&["ns1.example.com", "ns2.example.com"]), false), Some(V4.into()), Some(V6.into()));
        assert!(view.zone.unwrap().glue.iter().all(|g| g.ipv6.is_none()));
    }

    #[test]
    fn per_zone_mode_without_a_zone_names_no_pair() {
        let view = ns_pair_view(None, None, Some(V4.into()), None);
        assert_eq!(view.mode, "per_zone");
        assert_eq!(view.ns1, None);
        assert_eq!(view.ns2, None);
        assert!(view.zone.is_none());
        assert_eq!(view.notes.len(), 2);
    }

    #[test]
    fn a_zone_not_hosted_here_or_serving_other_names_is_pointed_out() {
        let view = ns_pair_view(None, facts("example.com", None, false), Some(V4.into()), None);
        let zone = view.zone.unwrap();
        assert!(!zone.hosted_here);
        assert!(view.notes[0].starts_with("example.com is not hosted on this server yet."));
        let view = ns_pair_view(None, facts("example.com", Some(&["ns1.other.net"]), false), Some(V4.into()), None);
        assert_eq!(
            view.notes[0],
            "This server serves ns1.other.net for example.com, not ns1.example.com and ns2.example.com. Reconcile the zone on the Domains page."
        );
    }

    #[test]
    fn glue_without_a_known_address_says_so() {
        let view = ns_pair_view(None, facts("example.com", Some(&["ns1.example.com", "ns2.example.com"]), false), None, None);
        assert!(view.notes[0].contains("this server's IPv4 address is not known"));
        assert!(view.zone.unwrap().glue.iter().all(|g| g.ipv4.is_none()));
    }
}
