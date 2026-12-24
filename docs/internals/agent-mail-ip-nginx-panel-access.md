# Agent mail IP, mail log, router, nginx and panel access

This is the per-file reference for `agent/src/handlers/mail_ip.rs` (which IP protocol outgoing mail uses, and which IPv4 address it leaves from), `agent/src/handlers/mail_log.rs` (Track delivery), `agent/src/handlers/mod.rs` (the agent's HTTP router), `agent/src/handlers/nginx.rs` (nginx http-level defaults, reload, and the access-log privacy format) and `agent/src/handlers/panel_access.rs` (the panel access allowlist). It holds what the source comments of these files used to say, anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the host fit together.

## `agent/src/handlers/mail_ip.rs`

Which IP protocol outgoing mail uses: a server-wide default and a choice per mail domain (routes `/mail/ip-settings` and `/mail/domains/{name}/ip-preference`). It also decides which IPv4 address Postfix sends from.

### Where the state lives (module overview)

Postfix itself holds the server-wide state, so a GET reports what Postfix does and nothing else can drift from it:

- `smtp_address_preference` (main.cf): the protocol tried first. The other one is the fallback.
- `smtp_bind_address6` (main.cf): set means Postfix may send over IPv6, and only from this address: the one published for it (`mail_ipv6`). With `smtp_bind_address_enforce` a connection that cannot use it fails softly and Postfix goes on to IPv4, instead of sending from an address nothing vouches for.
- `-o inet_protocols=ipv4` on the `smtp` and `relay` services (master.cf): Postfix sends over IPv4 only. Receiving is not touched: smtpd keeps main.cf's `inet_protocols`.
- `sender_dependent_default_transport_maps` (main.cf): an `inline:` table `@domain=smtp-ipv4:` / `@domain=smtp-ipv6:` for the domains with a choice of their own, and `@domain=smtp-ipv4only:` for the domains held to IPv4 (below). The first two master.cf services are `smtp` with their own `smtp_address_preference`; the third is `smtp` with `inet_protocols=ipv4`. The table lives in main.cf itself on purpose: no file or database that can be missing, stale or down, any of which makes Postfix defer all mail.
- `smtp_bind_address` (main.cf): the IPv4 address Postfix sends from. Set only on a server with several public addresses, when the one the A and SPF records publish is not the one the kernel sends from by itself (`ipv4_source`). It is written as `smtp_bind_address = $vps_panel_smtp_bind_address`, with the address in that parameter of our own (`BIND4_PIN`). That spelling is how a pin of this module is told from an address the operator set by hand, which is never touched.

The per-domain choice is stored in `mail.virtual_domains.ip_preference` (and `ip_forced`). The table is rebuilt from it on every change, when a mail domain is created (`domain_added`) and at agent start (`ensure_at_startup`), so a domain that is gone drops out by itself. Its stale entry is harmless until then: the services it names stay.

IPv6 is switched on for sending only when this server has an address to send from that is published for it (the one chosen under Settings > DNS & SSL > IPv6, else the panel hostname's AAAA; not one the panel merely picked from the interfaces), and either the live check (`mail_check::ipv6_check`: reverse DNS, HELO name, SPF) passes or the operator chose IPv6 with `force`. The reason: without that, a destination that is slow or greylists over IPv4 made Postfix fall back to an IPv6 address with no reverse DNS and no SPF entry, and Gmail and others answer that with a permanent 550: the mail bounced instead of being retried.

That check sees the mail domains of its day. A domain added later, or one whose SPF record is changed where its DNS is hosted, can lack `ip6:`, and its mail then fails SPF whenever Postfix uses IPv6. So each time the table is built the SPF record of every domain is looked up, and a domain whose record does not allow the IPv6 address is held to IPv4 (`held_domains`) until it does. So is, at once, a domain whose zone on this panel has IPv6 switched off (`dns.rs`), whatever public DNS still shows. A domain set to IPv6 with `force` is the operator's to decide (`virtual_domains.ip_forced`) and is never held.

### Constants and lock

- `SENDER_MAPS` = `sender_dependent_default_transport_maps`; `BIND4` = `smtp_bind_address`.
- `BIND4_PIN` = `vps_panel_smtp_bind_address`: our own main.cf parameter. It holds the IPv4 address Postfix is pinned to, and `smtp_bind_address` refers to it.
- `APPLY_LOCK` (a `tokio::sync::Mutex`): one change to Postfix at a time. Held by `put_settings`, `put_domain_preference`, `domain_added` and `ensure_at_startup`.

### `Protocol`

`ipv4` | `ipv6` (serialized lowercase).

### `Route`

How the per-domain table sends one domain's mail.

- `Ipv4`: IPv4 first, IPv6 as fallback.
- `Ipv6`: IPv6 first, IPv4 as fallback.
- `Ipv4Only`: IPv4 and nothing else, because the domain's SPF record does not allow the IPv6 address (or its zone has IPv6 off).
- `Route::service`: the master.cf service that sends this way: `smtp-ipv4`, `smtp-ipv6`, `smtp-ipv4only`.
- `Route::setting`: the `-o` setting that makes the service send this way: `smtp_address_preference=ipv4`, `smtp_address_preference=ipv6`, `inet_protocols=ipv4`.
- `Route::protocol`: the protocol tried first (`Ipv4Only` counts as IPv4).

### `Preference`

`default` | `ipv4` | `ipv6`. `Preference::from_db`: the stored value, trimmed; anything unexpected follows the server default (`Default`).

### `MailIpDomain`

- `preference`: what is stored for the domain.
- `effective`: what Postfix does for it right now.

### `MailIpSettings`

The GET response. `server_ipv6`: the IPv6 address mail can leave from; `None` when there is none. `ipv6_active`: Postfix sends over IPv6 at the moment (as first choice or fallback, or for the forced domains only).

### `DomainPref`

One mail domain's choice, as the database has it. `forced`: the choice was made with `force`. Only an IPv6 choice is kept that way (`forced_ipv6`): it stands whatever the domain's SPF record says.

### `Service`

One master.cf service, as `postconf -M` prints it. `overrides` are the `-o name=value` settings; `line` is the whole line, kept so the service can be put back exactly as it was (`undo_master`).

### `Postfix`

The settings read from Postfix.

- `preference`: `smtp_address_preference`: `ipv4`, `ipv6` or `any`.
- `bind4_raw`: `smtp_bind_address` as main.cf spells it.
- `bind4_pin`: the address in our own parameter (`BIND4_PIN`), only while `smtp_bind_address` refers to it.
- `pin_left_over`: main.cf still has our parameter though nothing refers to it: the operator replaced `smtp_bind_address` by hand. postconf warns about the unused line on every run, so `plan` drops it.
- `bind_enforce`: `None` on a Postfix that has no `smtp_bind_address_enforce` (before 3.7).

### `Bind4`

Who set `smtp_bind_address`, the IPv4 address Postfix sends from.

- `Unset`.
- `Ours(Option<String>)`: this module, to this address. `None`: our parameter is gone or empty, and Postfix sends from the default address.
- `ByHand(String)`: the operator, to this value. Never touched.

### `Sending`

Which protocols Postfix sends over.

- `Ipv4Only`.
- `Pinned(addr)`: both, IPv6 from this address only.
- `Unpinned`: both, IPv6 from whatever address the kernel picks: how every server was before this module existed.

### `allows_ipv6`

True when an `inet_protocols` value (comma or whitespace separated) contains `all` or `ipv6`, case-insensitively. Empty is false.

### `Postfix::service`, `Postfix::sending`

`service` finds a master.cf service by name with type `unix`. `sending` is `Ipv4Only` when the `smtp` unix service has an `inet_protocols` override that does not allow IPv6, or main.cf's `inet_protocols` does not; otherwise `Pinned` when `smtp_bind_address6` is set, else `Unpinned`.

### `Postfix::forced_only`

IPv6 is used by the forced domains only (`Ipv6Use::ForcedOnly`): the stock services are limited to IPv4, but the address is pinned (main.cf `inet_protocols` allows IPv6) and the table sends some domain through the IPv6-first service. Returns that address.

### `Postfix::default_protocol`

`any` (no fixed order) has no place in the API: it reads as the panel's default (IPv4), and a note (`notes`) says what Postfix is really set to.

### `Postfix::bind4`

Empty is `Unset`; a reference to `BIND4_PIN` (`is_pin_reference`) is `Ours(bind4_pin)`; anything else is `ByHand`. Postfix takes the address in brackets too, so `[203.0.113.9]` is unwrapped before parsing; a value that is not an address (e.g. `$some_other_parameter`) is kept verbatim.

### `is_pin_reference`

Whether a `smtp_bind_address` value is the reference to our own parameter: `$vps_panel_smtp_bind_address` or `${vps_panel_smtp_bind_address}`.

### `main_cf_defines`

Does main.cf define this parameter (a `name =` line, commented lines excluded)? Only asked for our own one, because postconf does not print a parameter nothing refers to.

### `parse_postconf`

`name = value` lines of `postconf` output into a map. The value keeps its own `=` signs.

### `parse_master`

`postconf -M` prints one service per line, `smtp unix - - y - - smtp -o syslog_name=postfix/$service_name`, and a setting whose value has spaces as `-o {name=value with spaces}`. A `{...}` setting is read up to the closing brace, as written in master.cf (`{ name = value }`) or as postconf prints it. `-oname=value` without a space is read too. Lines with fewer than 8 fields or starting with `#` are skipped.

### `postfix_from`

Builds a `Postfix` from `postconf` output. postconf prints our parameter only while `smtp_bind_address` refers to it, so `bind4_pin` is taken only when `bind4_raw` is the reference; a value that slipped through does not make the address ours. `myhostname` is lowercased, `bind_enforce` lowercased and empty treated as absent.

### `postconf`

Runs postconf. A server without Postfix gets a plain sentence, "Postfix is not installed on this server", not "No such file or directory".

### `read_postfix`

Reads main.cf parameters (`smtp_address_preference`, `inet_protocols`, `smtp_bind_address6`, `BIND4`, `BIND4_PIN`, `SENDER_MAPS`, `relayhost`, `config_directory`), `postconf -xh myhostname`, `postconf -h smtp_bind_address_enforce` and `postconf -M`.

- Our own parameter is unknown to postconf unless `smtp_bind_address` refers to it; that is a warning, the rest is printed all the same.
- `smtp_bind_address_enforce` is unknown to a Postfix before 3.7: then it is left alone (`bind_enforce: None`).
- When the bind is not ours, main.cf is read directly to set `pin_left_over`. Where the Postfix tools read main.cf: `MAIL_CONFIG` when the environment has it (non-empty), as they do themselves, else what postconf says for `config_directory`.

### `split_tables`

The tables in a main.cf list value, split on commas and whitespace outside braces: an `inline:{...}` table keeps the commas and spaces inside its braces.

### `build_table`

`inline:{@a.example=smtp-ipv6:,@b.example=smtp-ipv4:}` (sorted, since the entries are a `BTreeMap`); `None` when no domain has a choice of its own. Postfix looks a sender up as `@domain`.

### `parse_table`

The entries of a table this module wrote; `None` for anyone else's table (a `hash:` file, an `inline:` with a relay or nested braces, an unknown service name such as `smtp-ipv4only-old`).

### `sender_maps_value`

What `sender_dependent_default_transport_maps` should hold: the tables someone else put there, in their order, then ours, joined with `, `.

### `applied_entries`, `applied_holds`

The domains Postfix routes by our table right now; and those of them the table holds to IPv4 (`Route::Ipv4Only`).

### `fit_for_main_cf`

A name that is not a plain hostname (`crate::validate::is_safe_subdomain`) never goes into main.cf, not as a routed domain nor as a held one, and it is never looked up.

### `routes`

The table's entries: a domain in `held` is sent over IPv4 only (unless it is forced IPv6), any other one with a choice of its own by that choice. A domain that follows the server default has no entry.

### `domains_to_look_up`

The domains whose SPF record has to be looked up before the table is built: all of them, or only `added` (a domain created just now). Not one set to IPv6 with force (that choice stands whatever the record says). Not one whose zone has IPv6 off (`off`): it is held anyway.

### `held_domains`

The domains to hold to IPv4 because their SPF record does not vouch for the IPv6 address mail would leave from.

- `spf` is each domain's record checked against that address just now; a domain missing from it was not looked up or not reached in time.
- `Spf::Pass`, or no SPF record at all (`Spf::NoRecord`: then IPv4 is no better off), leaves the domain free. Any other definite result (Fail, SoftFail, Broken, ...) holds it.
- A lookup that failed (`Spf::Unknown`, or missing) says nothing, so what is known stands: where Postfix already sends over IPv6 (`established`) the domain stays as the table has it (`held_now`). But a domain created just now (`added`), and every domain when IPv6 is only now being switched on, is held until a lookup succeeds.
- A domain whose zone on this panel has IPv6 off (`off`) is held whatever the lookup says: its SPF record there has no `ip6:` term for this server any more, and public DNS shows the old record until it expires.
- Forced IPv6 domains and names unfit for main.cf are never held.

### `Ipv6Use`

How Postfix should use IPv6 for sending.

- `Off`: not at all, IPv4 only.
- `From(addr)`: as first choice or as fallback, from this address only.
- `ForcedOnly(addr)`: from this address, but only for the domains set to IPv6 with "Use IPv6 anyway", through their entries in the per-domain table; the stock services stay limited to IPv4. This is what a forced choice gets while the IPv6 check has not passed: nothing vouches for the address, so no other domain may fall back to it (a receiver refuses mail from an address without a matching PTR).
- `Untouched`: left as it is. For a server that has no IPv4 address and no IPv6 address fit to pin: limited to IPv4 it could not send any mail.

### `Pin4`

Which IPv4 address Postfix should send from.

- `To(addr)`: this one, the address records publish, on a server where the kernel would pick another.
- `Off`: the one the kernel picks. A pin of this module goes.
- `Keep`: as it is, because what the kernel would pick could not be read just now.

### `Desired`

What Postfix should be set to. `preference: None` leaves `smtp_address_preference` as it is. `entries`: domains with a choice of their own, and the ones held to IPv4. They are only routed while IPv6 is in use: without it every domain sends over IPv4 anyway.

### `Plan`

The edits that bring Postfix to a `Desired`, in an order that never leaves it half-way: main.cf must not name a service master.cf does not have yet, IPv6 must not be open before it is pinned to its address and before the table that holds domains to IPv4 is in place, and it must be closed before either is taken away.

- `drop`: main.cf parameters to take out (`postconf -X`), before anything else.
- `early`: main.cf settings (`name = value`) that are safe before master.cf.
- `master`: postconf argument lists that edit master.cf.
- `late`: main.cf settings that need the master.cf changes loaded first.
- `open`: postconf argument lists that let the stock services send over IPv6: the last step.

### `name_of`

The parameter a `name = value` setting is about.

### `service_sends`

Does this master.cf service send the way `route` asks? Command `smtp`, and: `Ipv4`/`Ipv6` need the matching `smtp_address_preference` and no `inet_protocols`; `Ipv4Only` needs `inet_protocols=ipv4`. A service of our name that somebody edited does not match and is written again.

### `plan`

Computes the `Plan` from `now` and `want`.

- `smtp_address_preference` goes in `early` when it differs.
- The IPv4 address: the pin goes in with the first write, and a pin that is no longer right goes before anything else (`drop`). The reason: with `smtp_bind_address_enforce` (set when IPv6 comes on, and it covers both protocols) an address that left the server would defer all mail sent over IPv4. An address the operator set by hand is not ours to change either way. Unset plus `Pin4::To` writes both `vps_panel_smtp_bind_address = <addr>` and `smtp_bind_address = $vps_panel_smtp_bind_address` in `early` (one `postconf -e`, so one write of main.cf: the pin is there when `smtp_bind_address_enforce` starts to count); a pin to a different address rewrites only our parameter; `Pin4::Off` with our pin drops both. `pin_left_over` drops our parameter unless it is being set or dropped already. A pin does not set `smtp_bind_address_enforce` by itself: a pin that cannot be applied must not stop mail on a server that sends over IPv4 only.
- Table entries count only while IPv6 is `From` or `ForcedOnly`; otherwise the desired table is empty.
- `From` / `ForcedOnly`: `smtp_bind_address6` and `smtp_bind_address_enforce = yes` (only when the Postfix knows the parameter) go in `early`. A new route service is added to `master` (`-M name/unix=name unix - - <chroot> - - smtp -o <setting>`) for each route the entries use, unless a matching one exists; a new service runs chrooted exactly when the stock `smtp` one does (default `n`). The table line goes to `early` when it empties the table (taking every entry away is safe at once) and to `late` otherwise (new entries may name a service master.cf only gets in this run). Only then, with the table in place (it is what keeps a domain whose SPF record lacks the IPv6 address on IPv4), the `smtp` and `relay` services (those whose command is `smtp`) lose `inet_protocols=ipv4` in `open` (`-P -X <name>/unix/inet_protocols`). With IPv6 for the forced domains only, the stock services instead stay (or go back to) IPv4 only, via `master`.
- `Untouched`: only a changed table is written (`early`).
- `Off`: `inet_protocols=ipv4` goes on `smtp` and `relay` in `master` first. Only once the stock services no longer send over IPv6 the table goes (its services still can, and a domain it held to IPv4 would be free), and with it the address, both in `late`: unpinned, Postfix would use any address for a moment. The preference and our extra services stay.

### `undo_master`

The postconf call that puts one master.cf edit back: the service, or the one setting of it, as `now` has it. The edit's last argument is `name/type=...` for a whole service, `name/type/setting[=value]` for one setting. A service that did not exist is removed (`-M -X`); a setting that did not exist is removed (`-P -X`).

### `undo_main_cf`

The postconf calls that put main.cf parameters back: to the value main.cf had for them (`explicit`, from `postconf -n`), via one `-e`, or out of main.cf again, via one `-X`.

### `undo`

The postconf calls that take a plan back, last step first (`open`, `late`, `master`, then `early` plus `drop`). They restore the parameters and services the plan touches and nothing else. The whole of main.cf and master.cf used to be written back from a copy, which also undid what was changed in between by someone else: the certificate paths `ssl.rs` sets after an order, or `myhostname` from Settings > Panel hostname. postconf locks the file for each edit, so these calls and theirs cannot lose one another's changes.

### `reload_postfix`

`systemctl reload postfix`; failure is only logged. It fails when Postfix is stopped; the files are right for its next start.

### `run_plan`

Runs the plan in order: `drop` (`postconf -X`), `early` (`postconf -e`), `master` calls, then `postfix check` and reload if any of those ran; `late` then check and reload; `open` then check and reload.

### `main_cf_values`

What main.cf itself says about the parameters a plan touches (`postconf -n`). One it does not mention is taken out again on the way back, not set to its default.

### `converge`

Bring Postfix to `want`. Every step is checked with `postfix check`, and Postfix is read back at the end; when a step fails or Postfix did not end up as asked ("Postfix did not take the new settings"), the settings and services the plan touched are put back as they were (`undo`), each failure to put one back only logged, then Postfix reloads. Returns whether anything had to change. Before anything is written, when IPv6 is to be used: does this Postfix read the table the way it is meant? `postmap -q @<first domain> <table>` must answer `<service>:`; a wrong answer here would misroute or defer mail, so it fails with "Postfix does not read the per-domain table as written; nothing was changed".

### `mail_ipv6`

The IPv6 address mail may leave from: one published for it. That is the address chosen under Settings > DNS & SSL > IPv6 while it is on an interface, else the one the panel hostname publishes, when it is on an interface here. An address the panel took by itself because it is the only one on the interfaces does not count: DNS has it only for the domains with IPv6 on, and nothing says receivers accept mail from it. When the lookup gives nothing (resolver trouble, or the AAAA was taken away) the address Postfix is pinned to (`Sending::Pinned`, or `Postfix::forced_only`) stays for as long as it is still on an interface: a failed lookup at boot must not switch IPv6 off, not even for the domains that alone send over IPv6. Whether Postfix then sends from the address is the live check's to say. A chosen address that is gone gives `None`, and the pinned one does not stand in for it. Postfix limited to IPv4 in main.cf (`inet_protocols`) gives `None` whatever the server has.

### `ipv6_missing_reason`

Why there is no IPv6 address to send from, and what to do about it, as a sentence: Postfix limited to IPv4 by `inet_protocols` (with the `postconf -e 'inet_protocols = all' && systemctl restart postfix` fix); the chosen address is no longer on this server; the panel hostname's AAAA points at an address not on this server; the server has an address but it is neither chosen nor published (with steps: choose it, give the HELO name an AAAA, set reverse DNS at the provider; or set a panel hostname when the host is a bare IP); or "This server has no public IPv6 address." The address offered is the first one on the interfaces that is not a private (fc00::/7, `server_ip::is_ula`) one.

### `mail_ipv4`

A server whose only address is private publishes nothing by itself; the address is then used for the checks here only (`mail_addrs`). The IPv4 address A and SPF records publish, and that mail should leave from (`server_ip::resolve_ipv4` has the rule). When the panel hostname could not be looked up (`facts.named` empty), an address this module pinned Postfix to stays for as long as it is on an interface: a failed lookup at boot must not move outgoing mail to another address. An address set by hand is never taken for ours.

### `is_private_v4`

String wrapper over `server_ip::is_private_v4`; unparsable is false.

### `Ipv4Source`

How the address IPv4 mail leaves from relates to the published one.

- `AsPublished`: nothing to do: the kernel sends from the published address by itself, or this server does not hold it (behind NAT), or it leaves through a private address (a gateway or VPN whose public address is not known).
- `Pin { default }`: the kernel would send from `default`, another public address of this server, and Postfix can be told to use the published one.
- `CannotPin { default, why }`: it would have to be told, but a connection from the published address might not get out; `why` says what is in the way.
- `Unknown`: what the kernel would send from could not be read.

### `ipv4_source`

`ipv4` is the published address, `leaves_by` the device packets from it leave through (`server_ip::route_dev_from`), `None` when not looked up. No address, an address on no interface or a private one gives `AsPublished`; no default source gives `Unknown`; a default source equal to the address or private gives `AsPublished`. Pinning is safe only when those packets leave through the interface the address is on: on a server with two uplinks and no routing rule for the second address they would go out of the first, where the provider drops them, and every delivery would time out. A mismatch, or a route that could not be read, gives `CannotPin`.

### `pin4_wanted`

The IPv4 pin Postfix should have: `To` the published address only for `Ipv4Source::Pin` and no `relayhost`. Mail handed to a relay host is judged by the relay's address, and the relay may only be reachable from the default one. `Unknown` source keeps the pin as it is (`Keep`) unless its address is known to be gone (`MailAddrs::pin4_gone`); everything else is `Off`.

### `Trigger`

- `Startup`: the agent started; nobody asked for a change.
- `Save { force }`: the operator saved a choice.
- `DomainAdded(name)`: this mail domain was created just now.

### `needs_check`

Does the live check have to run before `use_ipv6` can answer? `candidate`: there is an address to send from. `kept`: Postfix already sends over IPv6 from that address. `wants_ipv6`: IPv6 is the server default or some domain's choice. Never without a `candidate`. At start: only when not kept. On a save: unless IPv6 is wanted and either forced or kept. Never for a new domain.

### `use_ipv6`

May Postfix send over IPv6? Never without an address. At agent start, what was on stays on, and what was off comes on only when the check passes. On a save, a passing check switches it on; without one it stays on only while IPv6 is somebody's explicit choice (accepted earlier, after a passing check or with force), and goes off when IPv6 would merely be the fallback. Force on a save that chooses no IPv6 anywhere opens nothing. A new mail domain changes nothing about it.

### `MailAddrs`

The names and addresses the mail checks work with. Available without Postfix too (the HELO name is then the panel hostname).

- `helo`: the name Postfix introduces itself with.
- `ipv4`: the IPv4 address A and SPF records publish.
- `ipv6`: the IPv6 address mail can leave from.
- `ipv6_missing`: why `ipv6` is `None`, as a sentence.
- `has_ipv4`: the server can reach the internet over IPv4: a public address of its own or a default route (`Ipv4Facts::connected`), else asked from the kernel (`server_ip::has_no_ipv4_route`).
- `source4`: whether IPv4 mail leaves from `ipv4` by itself.
- `bind4`: who set the address Postfix sends IPv4 mail from.
- `relayhost`: the host Postfix hands all outgoing mail to; empty when it delivers the mail itself.
- `sends_ipv6`: Postfix sends over IPv6, from `ipv6`.
- `held`: the domains it sends over IPv4 only all the same, because their SPF record did not allow `ipv6`.
- `ipv6_off`: the zones on this panel whose IPv6 is switched off: their mail domains are held to IPv4 whatever public DNS shows (`held_domains`).

### `MailAddrs::pin4_gone`

The address this module pinned IPv4 mail to, when it has left the server since (and the interface list is not empty). The pin is released at the next agent start or save; until then Postfix cannot bind to it, and where `smtp_bind_address_enforce` is on (it is while IPv6 is in use) IPv4 deliveries are deferred.

### `helo_name`

Postfix's `myhostname`, else the panel host from the IPv6 facts.

### `addrs_from`

Assembles `MailAddrs` (`leaves_by`: see `ipv4_source`). `sends_ipv6` holds only when Postfix is `Pinned` to exactly `ipv6`; `held` is read from the applied table only then.

### `gather_addrs`

Gathers the IPv6 and IPv4 facts. Which way connections would go (`server_ip::route_dev_from`) is only asked for an address that would have to be pinned (first pass gives `CannotPin`). Reads `dns::zones_stored_off` into `ipv6_off` (failure only logged). Then: when the name Postfix introduces itself with is in a zone here whose IPv6 was switched off (`mail_check::helo_zone_switched_off`), that name has no AAAA any more, so the address's PTR no longer resolves back and receivers refuse mail sent over IPv6. Mail goes back to IPv4: `ipv6` and `sends_ipv6` are cleared and `ipv6_missing` says to switch IPv6 on for that zone. Only when the server has IPv4. A pinned or chosen address used to keep IPv6 on regardless. Only the stored choice counts: a zone that merely counts as off (no AAAA at its apex) may still give the HELO name its AAAA.

### `mail_addrs`

`pub(crate)`: `MailAddrs` with Postfix read if possible, for the mail checks.

### `domain_prefs`

`SELECT name, ip_preference, ip_forced FROM virtual_domains ORDER BY name`.

### `holds`

Look up the SPF records (`mail_check::spf_sweep`, only for `domains_to_look_up`) and decide which domains to hold to IPv4 (`held_domains`). `ipv6` is the address mail would leave from, `kept` whether Postfix already sends over IPv6 from it.

### `forced_domains`

The domains set to IPv6 with "Use IPv6 anyway", by `domains` as they will be. Without them (the database cannot be read), a Postfix that sends over IPv6 for the forced domains only keeps doing so for the domains its table sends that way: otherwise it would read as limited to IPv4 and they would lose IPv6, though the routing is meant to stay as it is. A Postfix that sends over IPv6 for every domain makes no domain out to be forced from its table.

### `settle`

Work out what Postfix should be set to and bring it there (`converge`). `default` is a new server-wide choice, `domains` every domain's choice as it will be (`None` when the database cannot be read: the table then stays as it is), `known_ready` the result of a live check the caller already ran. `dig` keeps the answers of that check for the SPF lookups made here.

- A domain set to IPv6 with "Use IPv6 anyway": its choice stands, for that domain only.
- `ready`: the caller's result; else `false` without the mail domains (the check cannot vouch for anyone then, its SPF part only warns: what IPv6 is used for stays as it is); else the check (`mail_check::ipv6_check_excusing`, excusing the forced domains) runs when `needs_check` says so, or while IPv6 is not open for everyone (`kept` false) and a forced domain exists: it decides whether the other domains may use the address too. The forced domains' own SPF records do not count against that: they are why the choice was forced. Once IPv6 is open, the usual rules apply: a domain whose SPF stops allowing the address is held to IPv4 by the table, it does not close IPv6 for every other domain.
- `on` = `use_ipv6(...)` or (candidate and some domain forced).
- Forcing one domain used to open IPv6 as the fallback of every domain, from an address that had failed the check. Unless the check passed (now, or earlier: `kept`) or IPv6 is the server-wide choice, only the forced domains get it (`Ipv6Use::ForcedOnly`, which also needs the server to have IPv4).
- IPv6 as the server-wide default does not open it for everyone by itself: only when the operator saves that default with "Use IPv6 anyway" right now (`server_wide_forced`). A stored default used to keep the exemption at every start and opened IPv6 for every domain from an address that failed the check (after a renumbering, say), because some domain was forced.
- No address: `Untouched` on a server without IPv4, else `Off`.
- Entries: without the database, the applied table; with `ForcedOnly`, only the forced domains; with `From` and IPv4, `routes` after `holds`. A server without IPv4 has nothing to hold a domain to.
- `pin4` comes from `pin4_wanted`.

### `require_ipv6_ready`

Refuse IPv6 as a choice while it is not fit to send from: 409 (`AgentError::Conflict`) with `mail_check::not_ready_message`.

### `require_spf_allows`

Refuse IPv6 as one domain's choice while the domain's own SPF record does not allow the address: it would be saved and the domain held to IPv4 all the same. The refusal is what lets the operator choose it with force, and a forced choice is not held. Skipped without an IPv6 address, on a server without IPv4, or for a name unfit for main.cf. A domain whose zone has IPv6 off is refused with a sentence to switch IPv6 on for it first or use "Use IPv6 anyway". Pass, no record and an unknown result are accepted.

### `routed_as_chosen`

Does the table send this domain the way it was chosen? A domain held to IPv4 counts as that, whatever was chosen, unless the choice was forced (then it is drift). A default domain with an entry is drift too.

### `ipv4_notes`

What to say about the address IPv4 mail leaves from, when it is not simply the published one. Nothing with a relay host: receivers judge mail that goes through a relay host by the relay's address. A hand-set `smtp_bind_address` different from the published address is reported with the way out (`postconf -X smtp_bind_address`), except a private address set by hand, which leaves through NAT: nothing to say. Then a pin that is gone (`pin4_gone`), then `Pin` (pinned already, or "Save this setting to make Postfix send from ...") and `CannotPin` (with `why`, and "Point the panel hostname at <default>, then run Reconcile on each domain").

### `notes`

The operator-facing notes of `MailIpSettings`: what Postfix does over IPv4/IPv6; a lost AAAA for the pinned address; domains not routed as chosen ("Save the choice again"); domains held because their zone has IPv6 off vs. held by SPF (with what to do; a forced domain is not held back); the forced-only state; IPv6 ready but unused; no IPv6 (with `ipv6_missing`, and the IPv6-only server left as it is); then `ipv4_notes`, a hand-set `smtp_address_preference` other than ipv4/ipv6 (empty shown as `any`), and the relayhost.

### `build_settings`

`effective` per domain: in the forced-only state, IPv6 only for the domains the table routes `Ipv6`; with `Ipv4Only` sending, IPv4; else the applied route's protocol or the default. Domains sorted by name. `ipv6_active` is true when sending is not `Ipv4Only`, and also in the forced-only state (`Postfix::forced_only` is `Some`); it is false only for `Ipv4Only` sending with no forced-only address.

### `get_settings`

`GET /mail/ip-settings`.

### `force_flag`

`force` counts only as a JSON boolean `true` (the string `"yes"` does not).

### `put_settings`

`PUT /mail/ip-settings` with `{ default_protocol: "ipv4" | "ipv6", force?: bool }`. IPv6 without force first requires a passing check (`require_ipv6_ready`), which is then passed as `known_ready`.

### `put_domain_preference`

`PUT /mail/domains/{name}/ip-preference` with `{ preference: "default" | "ipv4" | "ipv6", force?: bool }`. The name is trimmed, a trailing dot removed, lowercased; an unknown domain is 404. Only an IPv6 choice can be forced; it then stands whatever the domain's SPF record says. Postfix is read before anything is stored: nothing is stored on a server where Postfix cannot be asked. IPv6 without force requires both `require_ipv6_ready` and `require_spf_allows`. The choice is stored (`UPDATE virtual_domains SET ip_preference = ?, ip_forced = ?`) before `settle`; if `settle` fails, Postfix kept its old routing, so the stored choice goes back too.

### `domain_added`

A mail domain was created. While Postfix sends over IPv6, its SPF record is looked up right away and the table rebuilt, so that a domain whose record does not allow the IPv6 address sends over IPv4 from its first mail on. Without IPv6 (not `Sending::Pinned`) every domain sends over IPv4 anyway and nothing happens. Returns a sentence for the operator when the domain is held to IPv4 (one wording when its zone has IPv6 off, another for SPF). Never an error: the domain exists either way, and the next save or agent start builds the table again (a failed rebuild is only logged).

### `ensure_at_startup`

Runs at every agent start, so every server gets here with its next update, without install.sh. Brings Postfix in line with the rules at the top of this file: a server whose Postfix could fall back to an IPv6 address nothing vouches for is limited to IPv4, one that is fit for IPv6 is pinned to its address, the per-domain table is rebuilt from the database and the SPF records as they are now, and the IPv4 address is pinned or released. The operator's choices are not touched. No-op when Postfix is already as it should be, or is not installed. MariaDB may still be starting, so the domain read is tried 6 times, 10 seconds apart; after that the per-domain routing is left as it is (`domains: None`). The network may still be starting too: while the IPv6 address mail uses (`used_ipv6`) is not on an interface yet, it is looked for up to 6 times, 15 seconds apart (`settled_ipv6s`), and when the addresses cannot be read at all, mail routing is left as it is. Afterwards it notifies `mail_settings_applied`, plus `mail_ipv6_back` when Postfix ends up `Pinned`, or `mail_ipv6_dropped` when mail went out over IPv6 until now and is now limited to IPv4 (the operator hears that it no longer does); a failure notifies `mail_settings_failed`.

### Tests

Fixtures:

- `V4` = `198.51.100.127`; `V4B` = `203.0.113.9`, a second public address of the same server; `V6` = `2001:db8:1::1`.
- `MASTER`: master.cf as Ubuntu ships it, plus the installer's submission service, the way `postconf -M` prints them.
- `legacy`: a server as install.sh left it before this module: both protocols, IPv4 first, IPv6 from any address.
- `pinned4`: with the IPv4 address pinned by this module. `by_hand`: with `smtp_bind_address` set by hand. `sending_v6`: Postfix that sends over IPv6 from V6, with a given table.
- `after`: apply a plan the way postconf would, for the transitions. `undone`: apply the calls of an `undo`, in their order.
- `ServiceShape`: a service's name, type and settings. `shape`: everything about Postfix but the order of its services and the spelling of their lines.
- `explicit`: what `postconf -n` says about these parameters of `main_cf()`; `smtp_bind_address_enforce` and an unset pin are not in main.cf.
- `chosen`: facts with an address chosen under Settings > DNS & SSL > IPv6. `facts4`: the first interface address is the one connections leave from. `one_v4`: the usual server, one public IPv4 address with the panel hostname on it. `two_v4`: two public addresses on one interface; the panel hostname is on the second, connections leave from the first.

What each test pins:

- `postconf_and_master_cf_are_read`: parsing of postconf and master.cf; a bracketed, upper-case IPv6 bind is normalized; `sender_maps` keeps its own `=` signs; the whole service line is kept to put a service back as it was; `{...}` settings with spaces as master.cf may spell them, and `-o` without a space, are read.
- `the_ipv4_address_postfix_sends_from_is_this_modules_or_the_operators`: written by this module, the address is in our own parameter (`$name` or `${name}`); our parameter deleted means Postfix reads the reference as empty (`Ours(None)`); anything else is the operator's; postconf does not print our parameter once nothing refers to it, and a value that slipped through does not make the address ours; `main_cf_defines` ignores commented lines.
- `what_postfix_sends_over_follows_from_its_settings`: `Sending` derivation; `any` is not a choice the API has, it reads as the default.
- `the_per_domain_table_round_trips_and_leaves_other_tables_alone`: build/parse round trip; what each entry stands for; somebody else's tables are not ours to read or drop; replacing ours keeps theirs, removing ours leaves only theirs.
- `only_plain_domain_names_reach_main_cf`: an unsafe name is not routed, not held either, and never looked up.
- `a_domain_is_held_to_ipv4_while_its_spf_record_does_not_allow_the_ipv6_address`: no SPF record at all frees the domain (IPv4 would be no better off); held whatever was chosen, others as chosen; once the record is fixed the next build lets the domain go.
- `a_failed_spf_lookup_changes_nothing_that_is_known_and_holds_what_is_new`: a domain not reached before the time ran out (`slow.example` in the fixture) counts as a failed lookup; Postfix already on IPv6 keeps the table's state; IPv6 only now being switched on holds all; a domain created just now is held until its record was seen, and only that one is looked up then; the others keep their state.
- `a_domain_whose_zone_has_ipv6_off_is_held_at_once`: public DNS still showing `ip6:` does not matter: held, and not even looked up; a forced choice stands; switched on again, the lookup decides; the notes say why and what to do.
- `a_domain_set_to_ipv6_with_force_is_never_held`: its record is not even looked up; force means something for an IPv6 choice only.
- `a_server_without_a_published_ipv6_is_limited_to_ipv4`: what the agent does at its first start on an existing install; the operator's protocol choice and smtpd's protocols are untouched; the next start changes nothing.
- `switching_ipv6_on_pins_it_and_sets_the_table_before_it_opens`: order early (the address and the preference go into main.cf first, with enforce), master (then master.cf gets the services the table names), late (then main.cf gets the table, which keeps `old.example`, whose SPF record lacks the address, on IPv4), open (only then may the stock services send over IPv6); `relay` keeps the setting that was not ours.
- `switching_ipv6_off_closes_it_before_the_table_and_the_address_go`: the stock services first, because while they can still send over IPv6 the table is what keeps a held domain (`old.example`) off it; the stored choice survives: the preference and the services stay.
- `a_change_of_one_domain_touches_only_the_table`: a second domain on the same service needs nothing in master.cf; back to the server default the entry goes at once (`early`); a service somebody edited is written again before it is used; an address that moved is re-pinned.
- `holding_and_releasing_a_domain_needs_its_service_first_and_nothing_else`: a domain created with an SPF record that lacks the address gets its `smtp-ipv4only` service first, then its table entry; the stock services are not touched, every other domain keeps IPv6; a second held domain needs nothing in master.cf, the service is there already; when the record is fixed only the table changes, the service stays; a service of that name that does something else (somebody edited it) is written again.
- `a_postfix_without_bind_enforce_and_a_server_without_relay_are_handled`.
- `a_server_without_ipv4_is_never_limited_to_ipv4`: no IPv4 to fall back to and no IPv6 address fit to pin: the sending services stay as they are, only the stored choice is written.
- `the_ipv4_address_is_pinned_with_the_first_write_and_released_before_anything_else`: pin in one write; `smtp_bind_address_enforce` is not set for it (a pin that cannot be applied must not stop mail on an IPv4-only server); a moved address rewrites our parameter; no longer needed or right: both lines go first; unknown kernel choice touches nothing; our parameter deleted by hand is written again, or the rest dropped.
- `the_ipv4_pin_and_ipv6_come_on_in_one_write_and_the_pin_goes_before_ipv6_opens`: one `postconf -e` so the pin is there when enforce starts to count; a pinned address that left while IPv6 is on and the bind enforced is dropped before any other step.
- `an_address_the_operator_set_by_hand_is_never_touched`: whatever `Pin4`; when they replaced our pin, the parameter nothing refers to any more is taken out (postconf warns about it on every run) and their value stays; when they removed `smtp_bind_address` altogether and the pin is still needed it is set again, nothing dropped.
- `a_failed_change_is_taken_back_setting_by_setting`: IPv6 comes on with a pin, a held domain and a domain's own choice; the exact undo calls, last step first (stock services closed again, table back, services removed, first write undone: values main.cf had set again, unmentioned ones taken out); wherever the change stopped, the calls bring Postfix back.
- `taking_a_change_back_restores_a_replaced_service_and_a_dropped_pin`: Postfix sends over IPv6, pinned on IPv4 too, with a service of ours that somebody edited; the plan writes the edited service again and releases the pin, and its undo restores the service exactly as it was read; IPv6 off is undone by taking the setting out again and bringing the table and address back; nothing else is ever named (myhostname, certificate paths and whatever else changed in main.cf meanwhile stay).
- `the_ipv6_address_is_the_published_one_on_an_interface`: published but another machine's address, or on the server but unpublished, gives none; a failed lookup does not unpin an address that is still there, but an address that left the interface is gone, and a new published address replaces the pinned one; Postfix limited to IPv4 by hand gives none.
- `the_address_chosen_counts_for_mail_and_one_the_panel_picked_does_not`: chosen wins over the hostname while it is here; not even the pinned address stands in for a chosen one that is gone; automatic: the only address on the interfaces is what DNS records get (`server_ip::Ipv6Facts::address`), but mail does not use it without the panel hostname's AAAA.
- `the_ipv4_address_is_pinned_only_when_the_kernel_would_pick_another_and_it_is_safe`: one public address: the kernel sends from it by itself (`AsPublished`); the panel hostname on the second address of the same interface: `Pin` with the first as `default`; the second address on another interface (`eth1`) with no routing rule that sends its connections out there: they would leave through `eth0`, so `CannotPin` (its `why` says "would leave through eth0, not through eth1"); with such a rule they leave through `eth1`: safe, `Pin`; the route could not be read: not pinned either (`CannotPin`); behind NAT the published address is on no interface: binding to it would fail, and the kernel's choice is the right one anyway (`AsPublished`); connections leave through a private address (a VPN, a gateway): where they come out is not known, nothing is done (`AsPublished`); a LAN install published under its private address (`AsPublished`); no default route, or no `ip`: not known (`Unknown`).
- `the_pin_follows_the_published_address_and_survives_a_failed_lookup`: two addresses on one interface, safe: pinned to the published one; one address: no pin, and one that is there goes (`Pin4::Off`); not safe (packets would leave by another device): no pin; mail handed to a relay host is not pinned; a failed boot lookup keeps the pinned address and the pin while it is on an interface, without a pin the server's own address is taken; a hand-set address is never taken for ours; a pinned address that left drops the pin; an unreadable kernel choice keeps the pin unless its address is known gone.
- `the_reason_for_no_ipv6_says_what_to_do`: an unchosen, unpublished address (the private `fd00::` one skipped) is offered with the steps; an address chosen that has left the server since is named as "not an address of this server any more"; a hostname AAAA for another machine; no public IPv6 at all; no panel hostname set (bare IP); Postfix limited by `inet_protocols = ipv4`.
- `ipv6_is_only_used_when_it_was_checked_or_forced`: the full `(candidate, kept, wants_ipv6, trigger, ready) -> on` table. No address: never, not even forced (and no check). Agent start: what was on and pinned stays on, without a lookup; what was off (or unpinned) comes on only when the check passes. A save with IPv4 everywhere: IPv6 is the fallback only when it passes, and a fallback that no longer passes is switched off. IPv6 chosen with force: on without a check, and a later save elsewhere does not undo that choice. Force on a save that chooses no IPv6 anywhere opens nothing. A new mail domain neither runs the check nor switches anything (on stays on, off stays off, whatever the check would say).
- `settings_report_what_postfix_does_not_what_was_asked`: IPv6 chosen everywhere it can be, on a server that cannot use it (stock `smtp` limited to IPv4): every domain shows as IPv4 and a note says "IPv6 is chosen, but mail goes out over IPv4"; the same choices on a server that sends over IPv6 show what the table does; a choice Postfix has not been given yet shows as what really happens, and so does an entry for a domain that follows the default (drift notes).
- `a_held_domain_shows_as_ipv4_and_a_note_says_why_and_what_to_do`: what was chosen stays stored, what happens is IPv4; held is how they are meant to be routed, not drift; a forced domain the table holds is drift; while Postfix does not send over IPv6 nothing is held.
- `notes_say_where_ipv4_mail_leaves_from_when_that_is_not_plain`: the `ipv4_notes` cases: the usual server (one address): nothing to say about IPv4; two addresses, pinned by this module; not pinned yet ("Save this setting ..."); cannot be pinned (names the device the packets would leave through, and "Point the panel hostname at ..."); pinned to an address that has left the server since ("Save this setting to release it"); set by hand to another public address: reported, with the way out (`postconf -X smtp_bind_address`); by hand to the published address, or to a private one behind NAT, is as it should be; with a relay host only the relay note is shown.
- `notes_cover_a_ready_but_unused_ipv6_a_hand_set_order_and_a_relay`: includes the state before the agent's first start on an old install, and a server with IPv6 only left sending the way it does.
- `the_json_is_the_contracts`: the exact JSON shape of `MailIpSettings` and `force_flag`.
- `main_cf_now` (helper): main.cf as `postconf -n` lists it, without `config_directory`: with `MAIL_CONFIG` set, postconf lists it at some times and not at others.
- `real_postfix_takes_the_settings_and_gives_them_back` (ignored): the real Postfix tools (postconf, postmap, postfix check) against a copy of a Postfix configuration, never against /etc/postfix itself (it refuses a `MAIL_CONFIG` under `/etc`). Run:

  ```
  cp -a /etc/postfix /tmp/pf
  MAIL_CONFIG=/tmp/pf cargo test --manifest-path agent/Cargo.toml -- --ignored real_postfix
  ```

  It proves: from wherever the copy stands to IPv4 only without a pin; IPv6 on with one entry of each kind and the IPv4 address pinned; Postfix resolves the reference to the address, reads the table the way it is meant, and a second run finds nothing to do; a change Postfix does not take as asked (it reads the address back in lower case) is taken back completely; taking a change back does not undo what somebody else changed meanwhile (a certificate from ssl.rs, myhostname from system.rs); the operator replacing the pin by hand keeps their address and removes our unreferenced parameter; back to IPv4 only, the table and the IPv6 address go, the operator's address and the services stay.
- `a_forced_domain_gets_ipv6_for_itself_only`: starting from IPv4 only, one domain set to IPv6 with "Use IPv6 anyway" while the check does not pass: the stock services stay limited to IPv4, settled in one run; a server that sent over IPv6 for every domain (the old way a forced choice was applied) closes the stock services again; when the check passes later everyone may use IPv6.
- `forced_only_postfix` (helper): Postfix sending over IPv6 for `shop.example` only.
- `a_failed_lookup_keeps_the_address_the_forced_domains_send_from`: gone from the interfaces means nothing to keep; a lookup that answers still decides; limited to IPv4 for every domain means nothing pinned to keep.
- `without_the_database_the_forced_domains_come_from_the_table`: the database decides when it can be read; a Postfix that sends over IPv6 for every domain makes no domain out to be forced.

## `agent/src/handlers/mail_log.rs`

Track delivery: what Postfix did with mail to or from one address, read from the journal (Ubuntu logs every Postfix daemon under `postfix@-.service`). A message's lines share its queue ID, so the rows say who sent it and what happened to each recipient: delivered to a mailbox here, sent on to another server, deferred (Postfix keeps retrying), bounced, expired, or rejected before it was ever queued (relay denied, spam). Read-only.

### Constants

- `MAX_ROWS` = `200`: rows returned, newest first.
- `MAX_LINES` = `"200000"`: journal lines read at most, so a busy server's week cannot fill the agent's memory.

### `TrackQuery`

`address`, and `days` (default 3, `default_days`).

### `TrackRow`

- `time`: journal timestamp (short-iso) of the line the status comes from.
- `from`: envelope sender; empty for bounce notices (`from=<>`).
- `to`: empty while nothing has been tried yet (status `queued`).
- `orig_to`: the address the mail was sent to when a forwarder rewrote it.
- `status`: `delivered` | `sent` | `deferred` | `bounced` | `expired` | `rejected` | `queued`.

### `TrackResp`

`truncated`: more rows matched than `MAX_ROWS`.

### `track`

`GET /mail/track?address=&days=`. The address must be a full email address (`mail::mailbox_parts`; "enter a full email address"). `days` is clamped to 1..14. Runs `journalctl -q --no-pager -o short-iso -u postfix@-.service -u postfix.service --since <local time> -n 200000`, builds rows oldest first (`track_rows`), reverses them to newest first and truncates to `MAX_ROWS`.

### `LogLine`, `parse_line`

`prog` is e.g. `postfix/smtp`, `postfix/submission/smtpd`. A line is `<time> <host> postfix/<daemon>[pid]: [<queue id>: ]<text>`; `None` for anything that is not a Postfix line (e.g. dovecot's).

### `is_queue_id`

Short (hex) or long Postfix queue IDs: 6 to 20 ASCII alphanumerics, containing a digit or made only of `A`..`F`. Words like `NOQUEUE` or `warning` are not.

### `key_at`, `angle`, `plain`, `status_reason`

- `key_at`: where `key=` starts in a message: at the start or after a space, so `to=` never matches inside `orig_to=`.
- `angle`: `key=<value>` (from, to, orig_to).
- `plain`: `key=value` up to the next comma or space.
- `status_reason`: the remote side's answer, the parenthesised text after `status=...`.

### `mentions`

A line mentions the address when, lowercased, it contains `=<address>` or its `sasl_username` is the address.

### `reject_row`

Builds a `rejected` row from `NOQUEUE: reject: RCPT from h[ip]: 554 5.7.1 <a@b>: Relay access denied; from=<..> to=<..> ...` and `milter-reject: END-OF-MESSAGE from h[ip]: 5.7.1 Spam message rejected; from=<..> ...`. The detail is the text after `]: ` and before `; from=`.

### `track_rows`

One row per recipient of every message that mentions `address` (as sender, SASL login, recipient or forwarder source), plus mail rejected before it was queued. Oldest first.

- First pass: queue IDs of mentioning lines are wanted; a mentioning `NOQUEUE: reject:` line becomes a row directly.
- Second pass per wanted message: `client=` lines give the SASL user; `from=<` lines give the sender and `status=expired`; `milter-reject:` / `reject:` lines give rejected rows; `to=<` lines give recipient rows. A delivery by a program ending in `/lmtp`, `/local` or `/virtual` is local: `sent` becomes `delivered`. For a non-local relay the detail is `<relay>: <reason>`, otherwise just the reason. A retried recipient keeps only its latest attempt.
- Per message: no recipient and no rejection gives a `queued` row ("accepted, no delivery attempt logged yet"). Recipient rows are kept only when the address is the sender side (envelope sender or SASL user), the recipient, or `orig_to`; so a recipient of a multi-recipient message sees only its own row. A `deferred` recipient of an expired message shows as `expired`.

### Tests

The `LOG` fixture covers an inbound delivery through a forwarder via Dovecot LMTP, a near-miss address (`bjane@`), an authenticated outbound message to two recipients (one sent, one deferred then bounced), a `NOQUEUE` relay rejection, a milter spam rejection, a warning and a dovecot line.

- `a_mailbox_sees_its_mail_in_and_out_and_nothing_else`: the retried recipient shows only its last attempt; detail strings for local, relayed and rejected rows.
- `a_forwarder_address_finds_what_it_forwarded`.
- `a_recipient_of_a_multi_recipient_message_sees_only_its_own_row`.
- `deferred_then_expired_and_queued_messages`.
- `deliveries_over_ipv6_and_by_other_smtp_services_are_tracked`: the per-domain services (`smtp-ipv4`, `smtp-ipv6` in master.cf, `mail_ip.rs`) run the same `smtp` program, so their lines carry the same `postfix/smtp` tag; a service with its own `syslog_name` (the stock `relay`) logs as `postfix/relay/smtp`. Neither is local delivery. IPv6 addresses in brackets parse correctly.
- `queue_ids_and_fields`: queue ID shapes, field extraction, and that a dovecot line is not parsed.

## `agent/src/handlers/mod.rs`

`POST /transfers/manifest` reads a pulled bundle's manifest; `/transfers/mailsync/export`, `/transfers/mailsync/import` and `/transfers/remove` are the switch-over steps ([server-transfer.md](server-transfer.md)).

Declares every handler module and builds the agent's axum `Router` (`router`). The route groups, in order, with what each group's comment said:

- `/health`, `/sysinfo`, `/sysinfo/folders`.
- Apps: `/apps`, `/apps/{name}` and its `start`, `stop`, `restart`, `update`, `env`, `entrypoint`, `routing`, `env-files`, `git-status`, `source-state`.
- `/apps-update-queue`: Update all, one queue, one app at a time (`app_update_queue.rs`). Deliberately not under `/apps/` so it can never shadow an app with that name.
- Docker image apps (`docker_apps.rs`; deploy and update go through `/apps`): `/apps/{name}/docker`, `/apps/{name}/image-status`, `/docker/status`, `/docker/image-info`.
- Files (the visual filesystem browser: jailed roots plus trash): `/files/...`.
- Terminal (streamed one-shot shell execution): `/terminal/exec`.
- Nginx and system services: `/nginx/reload`.
- Sites (domain to backend port routing): `/sites`, `/sites/{domain}`, `/sites/{domain}/status`.
- Redirects (301/302 rules rendered into a per-domain nginx include): `/redirects/{domain}`. Then `/services` and `/services/{unit}/{action}` (`systemd.rs`).
- SSL: `/ssl`, `/ssl/issue`, `/ssl/renew`.
- DNS: zones, sign, reconcile, `ns-pair`, `public-check/{domain}`. IPv6 per domain (`ipv6.rs`: the switch, the records it means, the checks): `/dns/zones/{zone}/ipv6`. Then records. The server's IPv6 address and the default for new domains (`ipv6.rs`): `/ipv6/status`, `/ipv6/settings`.
- Mail: domains, mailboxes, mailbox usage. Forwarders and catch-alls (the rows Postfix's `virtual_alias_maps` reads): `/mail/aliases`. Track delivery (Postfix's journal for one address, `mail_log.rs`): `/mail/track`. Personal data requests (what the server holds about one email address or IP address outside panel.db, and erasing what can be): `/privacy/subject/search`, `/privacy/subject/erase`. `/mail/domains/{name}/ssl`: make sure a valid cert covers `mail.<tenant>` (re-issue the site cert with the SAN, or a standalone `mail.<tenant>` cert); returns a task id. Outgoing mail over IPv4 or IPv6: the server-wide default and a choice per domain (`mail_ip.rs`), and the live checks behind them (`mail_check.rs`; slow, they look records up in public DNS): `/mail/ip-settings`, `/mail/domains/{name}/ip-preference`, `/mail/ip-check`, `/mail/domains/{name}/dns-check`.
- Databases, MariaDB: `/db/...`.
- Databases, PostgreSQL: a separate `/pg/` prefix so the MariaDB endpoints stay untouched. Mirrors the MariaDB shape; the Postgres handler shells out to `sudo -u postgres psql` over peer auth. pgvector: per-database enable/disable plus a status probe the databases page uses to render each row's Enable/Enabled control (`/pg/pgvector`, `/pg/pgvector/enable`, `/pg/pgvector/disable`).
- Backups: `/backups`, `/backups/run`, `/backups/restore`.
- Server snapshots (move this server to another panel): `/server-snapshots/...`, the import routes in `crate::snapshot::import`, then `/notifications/test` and `/notifications/send` (`crate::notify`).
- Server transfer (copy chosen items to another server, `crate::transfer`, see [server-transfer.md](server-transfer.md)): `/transfers/inventory`, `/transfers/plan`, `/transfers/export`, `/transfers/bundles/{name}` and its `file`, `/transfers/check`, `/transfers/pull`, `/transfers/import`, `/transfers/discard`, `/transfers/{id}/status`. They sit after `/server-reset`.
- Firewall: `/firewall/...` and `/fail2ban/...`.
- Privacy, what the logs hold and for how long (`privacy.rs`): `/privacy/status`, `/privacy/apply`.
- SSH keys and server config: `/ssh/...`.
- Cron: `/cron/jobs`.
- System (the first-run wizard: service health, bulk apt upgrade, hostname change, self-update): `/system/...`, including `/system/panel-access` (`panel_access::set`).
- Swap file (`/swapfile`) and `vm.swappiness`: `/system/swap`.
- The server's own hostname (hostnamectl, `/etc/hosts`, cloud-init): `/system/hostname`.
- Quick install (apt and systemd recipes for common services): `/quick-install/...`, with roundcube, n8n and phpmyadmin settings.
- Tailscale (the quick-install recipe installs it; login, settings and connect/disconnect/logout go through the tailscale CLI): `/tailscale/...`.
- Tasks and log streams: `/tasks`, `/tasks/{id}`, `/tasks/{id}/stream`, `/logs/{unit}/stream`.

## `agent/src/handlers/nginx.rs`

nginx http-level defaults, the reload endpoint, `nginx -t`, and the nginx side of access-log privacy.

### `HTTP_DEFAULTS_CONF`, `HTTP_DEFAULTS_BODY`

`/etc/nginx/conf.d/vps-panel.conf`: http-level settings for every vhost, pulled in by the stock nginx.conf's `include /etc/nginx/conf.d/*.conf;`. nginx sizes `server_names_hash_bucket_size` to the CPU cache line (64), which fits server names up to 46 characters once several vhosts share a port: a longer one failed `nginx -t` ("could not build server_names_hash") and its site was rolled back. The body sets `server_names_hash_bucket_size 128;`, which fits names up to 110 characters, under a managed-by header.

### `ensure_http_defaults`

Installs that drop-in. Runs at every agent start, so existing boxes pick it up on their next update. No-op when the file is already current. Put back as it was (or removed if it did not exist) when `nginx -t` refuses it, e.g. when the operator already set the directive in nginx.conf, which makes ours a duplicate. Reloads nginx on success. Failures are only logged.

### `reload`, `test_config`

`reload` (`POST /nginx/reload`) runs `nginx -t` then `systemctl reload nginx`. `test_config` is `nginx -t`.

### Access-log privacy

Settings > Privacy. `privacy.rs` reads the settings and reports; the nginx side of it is here.

### `NGINX_CONF`, `LOG_PRIVACY_CONF`, `LOG_FORMAT_NAME`, `CONF_MARK`, `DEFAULT_ACCESS_LOG`

- `NGINX_CONF` = `/etc/nginx/nginx.conf`, nginx's main file. No vhost the panel writes sets `access_log`, so every site, app and the panel log through the one line of its http block, `access_log /var/log/nginx/access.log;`. That line comes BEFORE the include of conf.d, and `access_log` directives of one level add up: a second one in a drop-in would log every request twice, once in full. So while a privacy setting is on, the line is commented out with `CONF_MARK` and `LOG_PRIVACY_CONF` declares the log again in its own format; with the settings off the mark is taken out and the file is byte for byte what it was.
- `LOG_PRIVACY_CONF` = `/etc/nginx/conf.d/vps-panel-privacy.conf`; `LOG_FORMAT_NAME` = `vps_panel_privacy`; `CONF_MARK` = `#vps-panel-privacy: `.
- `DEFAULT_ACCESS_LOG` = `/var/log/nginx/access.log`: where nginx logs when no `access_log` is declared at all (Ubuntu's build).

### `ADDR_MAP`, `ADDR_MAP_DEFAULT`

`$remote_addr` to its masked form: the (regex, value) pairs of an nginx `map`, tried in this order; no match gives `ADDR_MAP_DEFAULT` (`0.0.0.0`), so a value nginx could not have printed for an address is never logged as it is. The result is what `privacy::mask_ip` gives for the same address (a test holds the two together): IPv4 with the last octet zeroed, IPv6 cut to its first three groups and written the short way (`2001:db8::1` becomes `2001:db8::`, not `2001:db8:0::`). nginx prints an IPv6 address in lower case with its longest run of zero groups as `::`, which is what the patterns rely on. Notes on individual patterns:

- `::` stands for the first two groups only when six follow it (`^::(a):x:x:x:x:x$` gives `0:0:a::`). Every other address that starts with `::` has three zero groups in front, `::ffff:203.0.113.87` (IPv4 on a dual-stack socket) included, and gives `::`.
- All eight groups written out, or the `::` further back: zero groups at the end of the first three join the `::` of the masked form (`^0:0:0:`, `^a:0:0:`, `^a:b:0:`, `^a:b:c:`).
- Named groups are prefixed `vps_panel_` so they cannot collide with other variables.

### `REQUEST_MAP`, `REFERER_MAP`

- `REQUEST_MAP`: `$request` ("GET /path?query HTTP/1.1") without its query string: everything from the first `?` up to the protocol goes, also when a request nginx refused had spaces in it. A request line without `?` is logged as it is (the map's default).
- `REFERER_MAP`: `$http_referer` up to its first `?`.

### `render_log_privacy`

`LOG_PRIVACY_CONF`'s content. `logs` are the `access_log` directives taken over from nginx.conf, each as "path" or "path extra parameters". It writes a header (what is masked or stripped, and that nginx.conf's line is commented out with the mark while this file exists), the `$vps_panel_log_addr` map when masking, the `$vps_panel_log_request` and `$vps_panel_log_referer` maps when stripping (the referer map has `"" "-"` because the combined format prints `-` for a request without a referrer), a `log_format vps_panel_privacy` in the combined format's shape (continuation lines padded to align), then one `access_log <path> vps_panel_privacy [extra];` per log. The format is declared before the `access_log` that names it.

### `Directive`

One directive of an nginx configuration file. `words`: its words, quotes taken off. `line` / `end_line`: the line of its first word and of its `;` or `{`, counted from 1. `context`: the blocks it sits in, outermost first (`["http", "server"]`).

### `directives`

The directives of a text in file order: enough of nginx's syntax (comments, quotes, blocks, backslash escapes) to find a directive and know where it sits. `${name}` is a variable, not a block: a `{` right after `$` stays in the word.

### `plain_word`

A word that can be copied into our own file as it is: non-empty, ASCII alphanumerics and `_./:=@,+-` only.

### `unmark`

nginx.conf with the marks taken out (indent kept): the operator's own file.

### `LogPlan`

What nginx.conf and `LOG_PRIVACY_CONF` should hold for the two settings. `dropin: None` means the file should not exist.

### `plan_log_privacy`

Works from the unmarked file, so it gives the same answer whatever state the last run left. An http-level `access_log <path>;` (or `... combined`, with or without buffer parameters) on a line of its own is taken over. One in the operator's own format, or `access_log off;`, is theirs: it stays, and `log_state` reports it. Details:

- Each taken-over directive is recorded in `taken` as (index of its line, what goes after `access_log` in our file); those lines are the ones marked.
- Both settings off: the unmarked file, no drop-in.
- With an http-level `access_log off;` nothing is taken over.
- A directive is taken only when it is on one line with nothing else on it but a comment after the `;`, its format is absent or `combined`, and every word is a `plain_word`. So a split line, a quoted path with spaces, or a line shared with another directive stays.
- The same log declared twice is still written once in our file (both lines are marked).
- No `access_log` at http level at all (and an `http` block exists) is nginx's built-in one, in the combined format: `DEFAULT_ACCESS_LOG` is declared in our file.
- An `access_log` in a server block of nginx.conf is not the http one and is left alone.

### `AccessLogAt`

An `access_log` directive and where it is. `format`: its log format, when it names one other than nginx's `combined`.

### `LogState`

What the configuration nginx reads (`nginx -T`) does with access logs.

- `dropin_loaded`: `LOG_PRIVACY_CONF` is part of the configuration.
- `masks`, `strips`: what our `log_format` in it does.
- `http_off`, `http_ours`, `http_full`: http level: `access_log off;`, logs in our format, logs in another.
- `http_implicit`: no `access_log` at http level at all: nginx's built-in combined log.
- `elsewhere`: a server or location with an `access_log` of its own that is neither off nor in our format: hand-written, and not ours to rewrite.

### `log_state`

Parses `nginx -T` output: it prints every file it read under a `# configuration file <path>:` line, the main one first. Directives in `stream`, `mail` and `events` blocks are ignored. Another included file does not say which block it is read in, so http level means the `http` context in the main file, or top level in our own drop-in.

### `dump_config`

`nginx -T`: the configuration as nginx reads it, every included file under its path. Fails when the configuration does not pass nginx's own test.

### `put_back`

Restores a file as it was, its modification time included: the status tells from that time whether nginx has reloaded since its configuration changed, and a change that was taken back is none.

### `log_privacy_pending`

Whether `apply_log_privacy` would change a file: the settings are not, or no longer, what is on disk. False when nginx.conf cannot be read.

### `apply_log_privacy`

Bring the access-log format to the two settings: write, test, reload. Returns `Ok(false)` when the files already were what they should be, and nothing was touched.

- nginx.conf may be a link; the write goes to the file it names (canonicalized), keeping its mode (default 0644).
- nginx.conf unreadable with both settings off and no drop-in: no nginx, nothing to set up and nothing of ours to take away (`Ok(false)`); otherwise an error.
- Order: our file first when turning on, nginx.conf first when turning off. In between the configuration is valid (it logs twice at worst), so a `nginx -t` another handler runs meanwhile does not fail on it.
- Then `nginx -T` must pass, and when the drop-in is wanted it must be loaded: otherwise "nginx.conf does not include /etc/nginx/conf.d/*.conf, so nginx would not read the log format".
- On an error everything written is put back as it was (`put_back`, modification times included), and the message ends "nginx's configuration was put back as it was." Except after a failed reload: the configuration is tested by then and stays for the next one ("The log format is saved and passes nginx -t, but nginx could not be reloaded ...; it applies from the next reload.").

### Tests

- `STOCK`: Ubuntu 24.04's nginx.conf, shortened between the parts that matter; tabs as in the package. `STOCK_LINE` is its access_log line, `MARKED_LINE` the same line marked.
- `directives_know_their_block_and_their_line`: comments with braces, quoted words over two lines, `${b}` variables, two directives on a line, nesting.
- `default_settings_leave_nginx_as_it_is`.
- `the_stock_access_log_is_taken_over_and_put_back_byte_for_byte`: the stock line is marked and the drop-in ends with `access_log /var/log/nginx/access.log vps_panel_privacy;`, the format declared before the `access_log` that names it; applying again, or another combination, starts from the same file; off gives the operator's file to the byte and no file of ours.
- `the_file_written_for_masked_addresses_without_query_strings`: the exact drop-in text.
- `an_access_log_the_operator_wrote_their_own_way_stays`: their own format, logging switched off, a line shared with something else, a split line, a quoted path: nginx.conf is not touched and our file only declares the format. Buffer parameters and a comment after it are no obstacle. The stock line a second time (added by hand while ours was on): both are commented out, the log is declared once. A server-block `access_log` is not the http one.
- `no_access_log_line_at_all_is_nginxs_built_in_one`.
- `log_state_reads_what_nginx_dumps`: untouched; on, with a hand-written vhost that logs by itself and one that does not, plus a stream block; the package put its own nginx.conf back, so both log now; the operator's own format is named; no `access_log` anywhere, and logging switched off.
- `nginx_map` (helper): what nginx does with a map: the first pattern that matches gives the value, with the named groups filled in.
- `nginx_text` (helper): `$remote_addr` for an IPv6 client, as nginx's `ngx_inet6_ntop()` prints it: lower case, the first longest run of two or more zero groups as `::`, the last 32 bits dotted for IPv4-mapped and -compatible ones.
- `nginx_masks_an_address_to_the_same_form_as_mask_ip`: `nginx_text` agrees with lines a real nginx 1.24 logged for these addresses (the ignored real-nginx test reads them back from one); masked forms equal `mask_ip`; every pattern of zero and non-zero groups (256 per value set), with values that also give the dotted forms.
- `what_is_not_an_address_is_never_logged_as_it_is`: odd values give `0.0.0.0`; nginx never prints a zone, but if it did the zone would go as well; text that starts like an address is cut to what a masked one keeps.
- `query_strings_leave_the_request_and_the_referrer`: including a request nginx refused (spaces in it), which is logged all the same.
- `http`, `log_len`, `timeless` (helpers): a GET to 127.0.0.1 with `Host: privacy.test` expecting 200; the access log's size; a log line with the time taken out.
- `new_lines` (helper): the lines the access log gained since it was `before` bytes long, polling up to 100 times every 50 ms; once enough lines are there it waits 200 ms more, because a request logged twice would show up a moment later.
- `apply_and_settle` (helper): apply, then give nginx the 700 ms it takes to start the workers that log the new way.
- `a_real_nginx_logs_masked_addresses_and_no_query_strings_and_is_put_back` (ignored, root only: needs a running nginx with the stock nginx.conf and changes its configuration for a moment): run on a disposable machine, by itself (the ignored privacy tests share the one nginx): `cargo test -- --ignored a_real_nginx`. It rewrites /etc/nginx/nginx.conf and reloads nginx several times, and puts everything back. In a container without systemd, put a `systemctl` on PATH that runs `nginx -s reload` for `reload nginx`. It uses a test vhost on port 18088 where `$remote_addr` comes from an `X-Test-Addr` header (so IPv6 clients can be tried on a machine without IPv6), and a hand-written vhost on 18089 with a log of its own. It proves: off is nginx's own format with nothing of ours on disk; masked and stripped logs each request once in that form; the hand-written vhost is found, not rewritten, and logs in full; every shape of IPv6 address and IPv4 matches `mask_ip`; each setting alone; a configuration nginx refuses (a broken drop-in) puts both files back as they were, to the modification time; off again restores the stock file to the byte and the stock line format.

## `agent/src/handlers/nginx_custom.rs`

Custom nginx directives per site or app domain (Domains > <domain> > Custom nginx directives, MCP `sites.get_nginx_custom` / `sites.set_nginx_custom`). `GET` and `PUT /sites/{domain}/nginx-custom`.

The text lives on disk only, in `/etc/nginx/vps-redirects/<domain>/custom.conf`: there is no panel.db copy. That folder is already included (`include /etc/nginx/vps-redirects/<domain>/*.conf;`) right after `server_name <domain>;` in the port 80 and port 443 server blocks of every panel-written site and app vhost, so the directives are in server context, survive every vhost re-render (routing, SSL issue or removal), and ride along in server snapshots, whose config section already carries `vps-redirects`. They are removed with the domain's vhost through `redirects::remove_domain_files` (site delete, app removed or moved to another domain, the name taken by the panel host). The `www.<domain>` redirect blocks do not include them.

On an SSL site the port 80 block also gets them; its `location /` only redirects to https, but an extra `location` there is served over plain http too. `location /` itself cannot be added (nginx refuses a duplicate location).

### `MAX_BYTES`, `HEADER`, `conf_path`

32 KiB. The file starts with a two-line `# Managed by vps-panel` header that `strip_header` takes off again, so the panel shows exactly what was saved. `conf_path` is `<redirects::domain_dir>/custom.conf`.

### `normalise`, `check_braces`

CRLF and CR become LF, leading blank lines and trailing whitespace are trimmed. Refused: more than `MAX_BYTES`, a NUL byte, an unclosed quote, and braces that do not balance outside quotes and comments. A `}` that would close more than the text opened is refused with its line number: it would end the site's server block and let the rest of the text sit at http level, where `nginx -t` could accept it (for example a whole extra `server {}`).

### `check_directives`, `statements`, `ALLOWED`, `UPSTREAM_ALLOWED`

`normalise` also runs `check_directives`, before anything is written or `nginx -t` runs: `nginx -t` itself opens every log file the config names, as root. `statements` splits the text the way nginx's own tokenizer does (a quote starts a quoted word only at the start of a word, so `a"b` is one plain word; `\` escapes the next character; `${` stays inside a variable name; a closing quote must be followed by a space, `;`, `{` or `)`), unescapes each word as nginx does, gives each statement its line and the block it is in, and refuses a `}` that would close the server block, an unclosed block or quote, and a last directive without `;`.

Only the directives in `ALLOWED` are accepted, plus the `proxy_`, `fastcgi_`, `uwsgi_`, `scgi_`, `grpc_` and `memcached_` ones whose rest is in `UPSTREAM_ALLOWED`: the ones that shape how this site answers. Not accepted: files nginx opens as root (`include`, certificates, keys, temp and cache folders), code (`load_module`, Perl, Lua, njs), and `server_name` or `listen`, which decide which names and ports the site has. Inside `types` every word is a type, only `include` is refused. `access_log` and `error_log` may be `off`, `stderr`, `syslog:...` or a path under `/var/log/nginx/` with no `.` or `..` segment. The refusal names the line and the directive.

`proxy_pass` and `grpc_pass` may not point at the panel's own port or at nginx itself on 80 or 443 (`check_proxy_target`, `check_address`). A variable in the address must have its value from a `set` in the same text (`fixed_variables`), except `$request_uri` and what follows a full port. A host name on one of those ports is looked up and refused when it leads to this server (`refuse_names_of_this_server`).

Saved text is not checked again at an update: it stays in force until it is saved the next time.

### `clean_nginx_error`, `nginx_rejection`

A refused `nginx -t` becomes an invalid-input error, "nginx -t refused the custom directives, so nothing was changed: <reason>", where the reason is nginx's stderr without the timestamp, level and pid prefix and without the "configuration file ... test failed" summary line. The reason names the file and line nginx stopped at (the custom file, or the vhost line it collides with).

### `get`

The saved text without the header, `""` when there is no file. Works for any safe domain name, also one with no vhost.

### `put`

Replaces the text. The panel's hostname, as it is now, is refused (its vhost has no such include). Empty text removes the file (and the folder when nothing else is in it), tests and reloads; the file is put back if nginx refuses. Otherwise `redirects::find_vhost` must find a panel-owned site or app vhost, the include is injected with `redirects::with_include` when an older vhost lacks it, the file is written, and `nginx -t` runs. When it fails, the previous file (or none, and the folder when this call created it) and the previous vhost are put back and nginx is not reloaded. On success `systemctl reload nginx`. Answers with the saved text, as `get`.

Tests: refused and accepted directives, log paths, proxy targets and variables, line numbers in the answers. Braces inside quotes, comments and `$`-regex counts pass while closing the server block, an unclosed block and an unclosed quote are refused; header round trip and line-ending normalisation; size and NUL limits; nginx error cleanup; the file sits in the folder the vhosts include.

## `agent/src/handlers/panel_access.rs`

Panel access allowlist (Settings > Panel access): which client addresses nginx lets through to the panel, the MCP endpoint included. Every server block of the panel vhost includes `ACCESS_CONF`; with no entries the file only holds a comment and nothing is restricted. The setting used to be stored and never applied. Locked out (a new home IP)? On the server: `vps-panel-agent access-reset`.

### Constants

- `ACCESS_CONF` = `/etc/nginx/vps-panel-access.conf`; `INCLUDE_LINE` = `include /etc/nginx/vps-panel-access.conf;`.
- `EMPTY_BODY`: a single managed-by comment line saying that with no entries every address may reach the panel.
- `SITES_AVAILABLE` = `/etc/nginx/sites-available`.

### `parse_entry`

Accepts `1.2.3.4`, `10.0.0.0/8` or `2001:db8::/32`, trimmed and normalized (lower-case IPv6). The prefix must be at most 32 (IPv4) or 128 (IPv6). Anything else (a hostname, `1.2.3/24`, injected text like `1.2.3.4; deny all`) is `None`.

### `render`

With no entries, `EMPTY_BODY` (no `deny`). Otherwise a header, one `allow <entry>;` per entry, then `allow 127.0.0.1;`, `allow ::1;` and `deny all;`: the box itself (health checks, curl on the server) always gets in.

### `with_include`

Adds `INCLUDE_LINE` after every `server_name` line of a vhost that has none, with the same indent; `None` when the vhost already mentions `vps-panel-access.conf`. On the HTTP-to-HTTPS redirect block it is harmless: `return 301` runs before nginx checks access, and the ACME location says `allow all`.

### `ensure_file`

Writes `EMPTY_BODY` to `ACCESS_CONF` (mode 0644) when it does not exist: vhosts that include the file fail `nginx -t` without it.

### `panel_vhosts`

Files in sites-available whose first line is the `# vps-panel-host:` marker every panel vhost writer puts there.

### `set`

`PUT /system/panel-access`. Validates and de-duplicates entries (an invalid one is "not an IP address or CIDR: ..."), ensures the file, and refuses a non-empty list when no panel vhost is found, since an allowlist would not apply. Then patches each panel vhost with the include, writes the access file, runs `nginx -t` ("nginx rejected the access list: ...") and reloads nginx. On any error the previous access file and every patched vhost are written back as they were.

### Tests

- `entries_are_validated_and_normalized`.
- `empty_list_restricts_nothing`: and a list ends with `deny all;`.
- `include_goes_after_each_server_name_once`: once per server block, and a second pass changes nothing.
