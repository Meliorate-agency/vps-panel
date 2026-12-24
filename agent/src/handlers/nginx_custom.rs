use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::nginx as nginx_handler;
use crate::handlers::redirects;
use crate::handlers::sites::PANEL_PORT;
use crate::state::AppState;
use crate::validate::is_safe_subdomain;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;

pub const MAX_BYTES: usize = 32 * 1024;
const HEADER: &str = "# Managed by vps-panel: custom nginx directives for this domain (Domains page).\n\
# Included inside the domain's server blocks. Edit them in the panel so nginx -t checks them.\n";

pub fn conf_path(domain: &str) -> PathBuf {
    redirects::domain_dir(domain).join("custom.conf")
}

#[derive(Deserialize)]
pub struct PutCustom {
    #[serde(default)]
    pub directives: String,
}

#[derive(Serialize)]
pub struct CustomDirectives {
    pub domain: String,
    pub directives: String,
    pub path: String,
}

pub fn strip_header(file: &str) -> String {
    file.strip_prefix(HEADER).unwrap_or(file).to_string()
}

pub fn render(directives: &str) -> String {
    let body = directives.trim_end();
    format!("{HEADER}{body}\n")
}

pub fn normalise(raw: &str) -> AgentResult<String> {
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_matches('\n').trim_end().to_string();
    if text.len() > MAX_BYTES {
        return Err(AgentError::Invalid(format!(
            "custom directives are limited to {} KB",
            MAX_BYTES / 1024
        )));
    }
    if text.contains('\0') {
        return Err(AgentError::Invalid("custom directives contain a NUL byte".into()));
    }
    check_directives(&text)?;
    Ok(text)
}

const LOG_DIR: &str = "/var/log/nginx/";

const ALLOWED: &[&str] = &[
    "absolute_redirect",
    "access_log",
    "add_after_body",
    "add_before_body",
    "add_header",
    "add_trailer",
    "addition_types",
    "aio",
    "alias",
    "allow",
    "ancient_browser",
    "ancient_browser_value",
    "auth_basic",
    "auth_basic_user_file",
    "auth_delay",
    "auth_request",
    "auth_request_set",
    "autoindex",
    "autoindex_exact_size",
    "autoindex_format",
    "autoindex_localtime",
    "break",
    "brotli",
    "brotli_buffers",
    "brotli_comp_level",
    "brotli_min_length",
    "brotli_static",
    "brotli_types",
    "brotli_window",
    "charset",
    "charset_types",
    "chunked_transfer_encoding",
    "client_body_buffer_size",
    "client_body_in_file_only",
    "client_body_in_single_buffer",
    "client_body_timeout",
    "client_header_buffer_size",
    "client_header_timeout",
    "client_max_body_size",
    "connection_pool_size",
    "create_full_put_path",
    "dav_access",
    "dav_methods",
    "default_type",
    "deny",
    "directio",
    "directio_alignment",
    "disable_symlinks",
    "empty_gif",
    "error_log",
    "error_page",
    "etag",
    "expires",
    "flv",
    "gunzip",
    "gunzip_buffers",
    "gzip",
    "gzip_buffers",
    "gzip_comp_level",
    "gzip_disable",
    "gzip_http_version",
    "gzip_min_length",
    "gzip_proxied",
    "gzip_static",
    "gzip_types",
    "gzip_vary",
    "http2",
    "http2_body_preread_size",
    "http2_chunk_size",
    "http2_max_concurrent_pushes",
    "http2_max_concurrent_streams",
    "http2_push",
    "http2_push_preload",
    "if",
    "if_modified_since",
    "ignore_invalid_headers",
    "image_filter",
    "image_filter_buffer",
    "image_filter_interlace",
    "image_filter_jpeg_quality",
    "image_filter_sharpen",
    "image_filter_transparency",
    "image_filter_webp_quality",
    "index",
    "internal",
    "keepalive_disable",
    "keepalive_requests",
    "keepalive_time",
    "keepalive_timeout",
    "large_client_header_buffers",
    "limit_conn",
    "limit_conn_dry_run",
    "limit_conn_log_level",
    "limit_conn_status",
    "limit_except",
    "limit_rate",
    "limit_rate_after",
    "limit_req",
    "limit_req_dry_run",
    "limit_req_log_level",
    "limit_req_status",
    "lingering_close",
    "lingering_time",
    "lingering_timeout",
    "location",
    "log_not_found",
    "log_subrequest",
    "max_ranges",
    "merge_slashes",
    "min_delete_depth",
    "mirror",
    "mirror_request_body",
    "modern_browser",
    "modern_browser_value",
    "more_clear_headers",
    "more_clear_input_headers",
    "more_set_headers",
    "more_set_input_headers",
    "mp4",
    "mp4_buffer_size",
    "mp4_limit_rate",
    "mp4_limit_rate_after",
    "mp4_max_buffer_size",
    "mp4_start_key_frame",
    "msie_padding",
    "msie_refresh",
    "open_file_cache",
    "open_file_cache_errors",
    "open_file_cache_min_uses",
    "open_file_cache_valid",
    "open_log_file_cache",
    "output_buffers",
    "override_charset",
    "port_in_redirect",
    "postpone_output",
    "random_index",
    "read_ahead",
    "real_ip_header",
    "real_ip_recursive",
    "recursive_error_pages",
    "referer_hash_bucket_size",
    "referer_hash_max_size",
    "request_pool_size",
    "reset_timedout_connection",
    "resolver",
    "resolver_timeout",
    "return",
    "rewrite",
    "rewrite_log",
    "root",
    "satisfy",
    "secure_link",
    "secure_link_md5",
    "secure_link_secret",
    "send_lowat",
    "send_timeout",
    "sendfile",
    "sendfile_max_chunk",
    "server_name_in_redirect",
    "server_tokens",
    "set",
    "set_real_ip_from",
    "slice",
    "source_charset",
    "ssi",
    "ssi_last_modified",
    "ssi_min_file_chunk",
    "ssi_silent_errors",
    "ssi_types",
    "ssi_value_length",
    "ssl_buffer_size",
    "ssl_ciphers",
    "ssl_early_data",
    "ssl_prefer_server_ciphers",
    "ssl_protocols",
    "ssl_session_cache",
    "ssl_session_tickets",
    "ssl_session_timeout",
    "ssl_stapling",
    "ssl_stapling_responder",
    "ssl_stapling_verify",
    "ssl_verify_client",
    "ssl_verify_depth",
    "stub_status",
    "sub_filter",
    "sub_filter_last_modified",
    "sub_filter_once",
    "sub_filter_types",
    "subrequest_output_buffer_size",
    "tcp_nodelay",
    "tcp_nopush",
    "try_files",
    "types",
    "types_hash_bucket_size",
    "types_hash_max_size",
    "underscores_in_headers",
    "uninitialized_variable_warn",
    "userid",
    "userid_domain",
    "userid_expires",
    "userid_flags",
    "userid_mark",
    "userid_name",
    "userid_p3p",
    "userid_path",
    "userid_service",
    "valid_referers",
];

const UPSTREAM_PREFIXES: &[&str] = &["proxy_", "fastcgi_", "uwsgi_", "scgi_", "grpc_", "memcached_"];

const UPSTREAM_ALLOWED: &[&str] = &[
    "bind",
    "buffer_size",
    "buffering",
    "buffers",
    "busy_buffers_size",
    "cache",
    "cache_background_update",
    "cache_bypass",
    "cache_convert_head",
    "cache_key",
    "cache_lock",
    "cache_lock_age",
    "cache_lock_timeout",
    "cache_max_range_offset",
    "cache_methods",
    "cache_min_uses",
    "cache_revalidate",
    "cache_use_stale",
    "cache_valid",
    "catch_stderr",
    "connect_timeout",
    "cookie_domain",
    "cookie_flags",
    "cookie_path",
    "force_ranges",
    "gzip_flag",
    "headers_hash_bucket_size",
    "headers_hash_max_size",
    "hide_header",
    "http_version",
    "ignore_client_abort",
    "ignore_headers",
    "index",
    "intercept_errors",
    "keep_conn",
    "limit_rate",
    "max_temp_file_size",
    "method",
    "modifier1",
    "modifier2",
    "next_upstream",
    "next_upstream_timeout",
    "next_upstream_tries",
    "no_cache",
    "param",
    "pass",
    "pass_header",
    "pass_request_body",
    "pass_request_headers",
    "read_timeout",
    "redirect",
    "request_buffering",
    "send_lowat",
    "send_timeout",
    "set_body",
    "set_header",
    "socket_keepalive",
    "split_path_info",
    "ssl_ciphers",
    "ssl_name",
    "ssl_protocols",
    "ssl_server_name",
    "ssl_session_reuse",
    "ssl_verify",
    "ssl_verify_depth",
    "store",
    "store_access",
    "string",
    "temp_file_write_size",
];

fn allowed_directive(name: &str) -> bool {
    ALLOWED.contains(&name)
        || UPSTREAM_PREFIXES
            .iter()
            .any(|p| name.strip_prefix(p).is_some_and(|rest| UPSTREAM_ALLOWED.contains(&rest)))
}

fn log_target_allowed(arg: &str) -> bool {
    if arg == "off" || arg == "stderr" || arg.starts_with("syslog:") {
        return true;
    }
    let Some(rest) = arg.strip_prefix(LOG_DIR) else {
        return false;
    };
    !rest.is_empty() && !rest.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

fn unescape(raw: &[u8]) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' && i + 1 < raw.len() {
            match raw[i + 1] {
                b'"' | b'\'' | b'\\' => out.push(raw[i + 1]),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'n' => out.push(b'\n'),
                other => {
                    out.push(b'\\');
                    out.push(other);
                }
            }
            i += 2;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

#[derive(Debug, PartialEq)]
pub struct Statement {
    pub words: Vec<String>,
    pub line: usize,
    pub inside: Option<String>,
}

pub fn statements(text: &str) -> AgentResult<Vec<Statement>> {
    let bytes = text.as_bytes();
    let mut out: Vec<Statement> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut open: Vec<String> = Vec::new();
    let mut line = 1usize;
    let mut first_line = 1usize;
    let mut start = 0usize;
    let mut between_words = true;
    let mut after_quote = false;
    let mut comment = false;
    let mut escaped = false;
    let mut variable = false;
    let mut quote: Option<u8> = None;
    let refuse = |line: usize, what: &str| {
        AgentError::Invalid(format!("line {line} of the custom directives: {what}"))
    };
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'\n' {
            line += 1;
            comment = false;
        }
        if comment {
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        let mut ends = false;
        if after_quote {
            after_quote = false;
            between_words = true;
            if is_space(c) {
                continue;
            }
            match c {
                b';' | b'{' => ends = true,
                b')' => {}
                _ => return Err(refuse(line, "there must be a space or `;` after a closing quote")),
            }
        }
        if ends {
        } else if between_words {
            start = i;
            if words.is_empty() {
                first_line = line;
            }
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => continue,
                b';' | b'{' => {
                    if words.is_empty() {
                        return Err(refuse(line, &format!("unexpected `{}`", c as char)));
                    }
                    ends = true;
                }
                b'}' => {
                    if !words.is_empty() {
                        return Err(refuse(line, "unexpected `}`; is a `;` missing before it?"));
                    }
                    if open.pop().is_none() {
                        return Err(refuse(
                            line,
                            "this `}` would close the site's server block; \
                             custom directives must stay inside it",
                        ));
                    }
                    continue;
                }
                b'#' => {
                    comment = true;
                    continue;
                }
                _ => {
                    between_words = false;
                    match c {
                        b'\\' => escaped = true,
                        b'$' => variable = true,
                        b'"' | b'\'' => {
                            start = i + 1;
                            quote = Some(c);
                        }
                        _ => {}
                    }
                    continue;
                }
            }
        } else {
            if c == b'{' && variable {
                continue;
            }
            variable = false;
            if c == b'\\' {
                escaped = true;
                continue;
            }
            if c == b'$' {
                variable = true;
                continue;
            }
            match quote {
                Some(q) if c == q => {
                    quote = None;
                    after_quote = true;
                }
                None if is_space(c) || c == b';' || c == b'{' => {
                    between_words = true;
                    ends = !is_space(c);
                }
                _ => continue,
            }
            words.push(unescape(&bytes[start..i]));
        }
        if ends {
            let words = std::mem::take(&mut words);
            let inside = open.last().cloned();
            if c == b'{' {
                open.push(words[0].clone());
            }
            out.push(Statement { words, line: first_line, inside });
        }
    }
    if quote.is_some() {
        return Err(refuse(first_line, "a quote is never closed"));
    }
    if !words.is_empty() || !between_words {
        return Err(refuse(first_line, "the last directive has no `;` at its end"));
    }
    if !open.is_empty() {
        return Err(AgentError::Invalid(format!(
            "custom directives open {} more `{{` than they close",
            open.len()
        )));
    }
    Ok(out)
}

fn refusal(s: &Statement) -> Option<String> {
    let name = s.words[0].as_str();
    if s.inside.as_deref() == Some("types") {
        return (name == "include").then(|| "`include` is not allowed inside `types`: list the types here".into());
    }
    if name == "server_name" || name == "listen" {
        return Some(format!(
            "`{name}` is not allowed in custom directives: they are for this site only. \
             Add another name as its own site on the Domains page"
        ));
    }
    if !allowed_directive(name) {
        return Some(format!(
            "`{name}` is not one of the directives the panel accepts here. Custom directives shape how \
             this site answers; they cannot name files that nginx opens as root, load code, or change \
             which names, ports or certificates it uses"
        ));
    }
    if name == "access_log" || name == "error_log" {
        let target = s.words.get(1).map(String::as_str).unwrap_or("");
        if !log_target_allowed(target) {
            return Some(format!(
                "`{name}` may only write under {LOG_DIR} (or be `off`, `stderr` or `syslog:`): \
                 nginx opens log files as root"
            ));
        }
    }
    None
}

pub fn check_directives(text: &str) -> AgentResult<Vec<(String, u32)>> {
    let list = statements(text)?;
    let values = fixed_variables(text, &list);
    let mut names = Vec::new();
    for s in &list {
        let checked = match refusal(s) {
            Some(why) => Err(why),
            None if s.words[0] == "proxy_pass" || s.words[0] == "grpc_pass" => {
                let target = s.words.get(1).map(String::as_str).unwrap_or("");
                check_proxy_target(target, &values, 0, &mut names)
                    .map_err(|why| format!("`{}`: {why}", s.words[0]))
            }
            None => Ok(()),
        };
        checked.map_err(|why| {
            AgentError::Invalid(format!("line {} of the custom directives: {why}", s.line))
        })?;
    }
    Ok(names)
}

fn fixed_variables(text: &str, list: &[Statement]) -> BTreeMap<String, Vec<String>> {
    let lower = text.to_ascii_lowercase();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut changing: Vec<String> = Vec::new();
    for s in list {
        let Some(name) = s.words.get(1).and_then(|w| w.strip_prefix('$')) else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        match (s.words[0].as_str(), s.words.get(2)) {
            ("set", Some(value)) if !value.contains('$') => out.entry(name).or_default().push(value.clone()),
            ("set", _) | ("auth_request_set", _) => changing.push(name),
            _ => {}
        }
    }
    out.retain(|name, _| {
        !changing.contains(name)
            && !lower.contains(&format!("<{name}>"))
            && !lower.contains(&format!("'{name}'"))
    });
    out
}

fn split_variable(text: &str) -> (String, &str) {
    let after = &text[1..];
    if let Some(inner) = after.strip_prefix('{') {
        let end = inner.find('}').unwrap_or(inner.len());
        return (inner[..end].to_ascii_lowercase(), inner.get(end + 1..).unwrap_or(""));
    }
    let end = after
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(after.len());
    (after[..end].to_ascii_lowercase(), &after[end..])
}

const NOT_FIXED: &str = "write the address it forwards to in full, such as http://127.0.0.1:3000; \
                         a variable there must be given its value with `set` in these directives";

fn check_proxy_target(
    target: &str,
    values: &BTreeMap<String, Vec<String>>,
    depth: usize,
    names: &mut Vec<(String, u32)>,
) -> Result<(), String> {
    if depth > 4 {
        return Err(NOT_FIXED.into());
    }
    let expand = |before: &str, name: &str, after: &str, names: &mut Vec<(String, u32)>| {
        let Some(known) = values.get(name) else {
            return Err(NOT_FIXED.to_string());
        };
        known
            .iter()
            .try_for_each(|v| check_proxy_target(&format!("{before}{v}{after}"), values, depth + 1, names))
    };
    if target.starts_with('$') {
        let (name, after) = split_variable(target);
        if name == "scheme" {
            return check_proxy_target(&format!("http{after}"), values, depth + 1, names);
        }
        return expand("", &name, after, names);
    }
    let (scheme, rest) = target.split_once("://").unwrap_or(("", target));
    if scheme.contains('$') {
        return Err(NOT_FIXED.into());
    }
    if rest.to_ascii_lowercase().starts_with("unix:") {
        return Ok(());
    }
    let end = rest.find(['/', '?', '$']).unwrap_or(rest.len());
    let address = &rest[..end];
    if !rest[end..].starts_with('$') {
        return check_address(address, names);
    }
    let (name, after) = split_variable(&rest[end..]);
    if name == "request_uri" {
        return check_address(address, names);
    }
    if values.contains_key(&name) {
        return expand(&target[..target.len() - rest.len() + end], &name, after, names);
    }
    match split_port(address).1 {
        Some(port) if !RESERVED_PORTS.iter().any(|p| p.to_string().starts_with(port.trim_start_matches('0'))) => {
            check_address(address, names)
        }
        _ => Err(NOT_FIXED.into()),
    }
}

const RESERVED_PORTS: [u32; 3] = [PANEL_PORT as u32, 80, 443];

fn split_port(address: &str) -> (&str, Option<&str>) {
    if let Some(inner) = address.strip_prefix('[') {
        let (host, after) = inner.split_once(']').unwrap_or((inner, ""));
        return (host, after.strip_prefix(':'));
    }
    match address.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (address, None),
    }
}

fn check_address(address: &str, names: &mut Vec<(String, u32)>) -> Result<(), String> {
    let (host, port) = split_port(address);
    let port: u32 = match port {
        Some(p) => p.parse().map_err(|_| NOT_FIXED.to_string())?,
        None => 80,
    };
    if !RESERVED_PORTS.contains(&port) {
        return Ok(());
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let last = host.rsplit('.').next().unwrap_or("");
    let ip = host.parse::<IpAddr>().ok();
    let here = match ip {
        Some(ip) => is_local_ip(ip),
        None => last == "localhost" || last.is_empty() || last.starts_with(|c: char| c.is_ascii_digit()),
    };
    if port == PANEL_PORT as u32 && (here || ip.is_none()) {
        return Err(format!(
            "{address} is the panel's own port. Use the port the app listens on; \
             for an app on another server, write that server's IP address"
        ));
    }
    if here {
        return Err(format!(
            "{address} is nginx itself on this server. Use the port the app listens on"
        ));
    }
    if ip.is_none() {
        names.push((host, port));
    }
    Ok(())
}

fn is_local_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

async fn refuse_names_of_this_server(names: Vec<(String, u32)>) -> AgentResult<()> {
    for (host, port) in names {
        let lookup = tokio::net::lookup_host((host.clone(), port as u16));
        let Ok(Ok(found)) = tokio::time::timeout(std::time::Duration::from_secs(5), lookup).await else {
            continue;
        };
        if found.into_iter().any(|a| is_local_ip(a.ip())) {
            return Err(AgentError::Invalid(format!(
                "custom directives: {host} is this server's own name, so that address is nginx itself. \
                 Use the port the app listens on"
            )));
        }
    }
    Ok(())
}

pub fn clean_nginx_error(stderr: &str) -> String {
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.ends_with("test failed") && !l.ends_with("syntax is ok"))
        .map(|l| {
            for level in ["[emerg] ", "[crit] ", "[alert] ", "[error] ", "[warn] "] {
                if let Some((_, rest)) = l.split_once(level) {
                    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '#');
                    return rest.strip_prefix(": ").unwrap_or(rest).to_string();
                }
            }
            l.to_string()
        })
        .collect();
    if lines.is_empty() {
        stderr.trim().to_string()
    } else {
        lines.join("\n")
    }
}

fn nginx_rejection(e: AgentError) -> AgentError {
    match e {
        AgentError::Subprocess { stderr, .. } => AgentError::Invalid(format!(
            "nginx -t refused the custom directives, so nothing was changed: {}",
            clean_nginx_error(&stderr)
        )),
        other => other,
    }
}

async fn refuse_panel_host(state: &AppState, domain: &str) -> AgentResult<()> {
    let panel_host = crate::server_ip::panel_host_now(&state.config.panel_host).await;
    if !panel_host.is_empty() && domain.eq_ignore_ascii_case(&panel_host) {
        return Err(AgentError::Conflict(
            "the panel's own vhost does not take custom directives".into(),
        ));
    }
    Ok(())
}

pub async fn get(
    State(_state): State<AppState>,
    Path(domain): Path<String>,
) -> AgentResult<Json<CustomDirectives>> {
    if !is_safe_subdomain(&domain) {
        return Err(AgentError::Invalid("invalid domain".into()));
    }
    let path = conf_path(&domain);
    let directives = match tokio::fs::read_to_string(&path).await {
        Ok(s) => strip_header(&s).trim_end().to_string(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(AgentError::Io(e)),
    };
    Ok(Json(CustomDirectives {
        domain,
        directives,
        path: path.display().to_string(),
    }))
}

pub async fn put(
    State(state): State<AppState>,
    Path(domain): Path<String>,
    Json(req): Json<PutCustom>,
) -> AgentResult<Json<CustomDirectives>> {
    if !is_safe_subdomain(&domain) {
        return Err(AgentError::Invalid("invalid domain".into()));
    }
    refuse_panel_host(&state, &domain).await?;
    let text = normalise(&req.directives)?;
    refuse_names_of_this_server(check_directives(&text)?).await?;
    let path = conf_path(&domain);
    let before = tokio::fs::read(&path).await.ok();

    if text.is_empty() {
        if before.is_none() {
            return get(State(state), Path(domain)).await;
        }
        fs_atomic::remove_if_exists(&path).await?;
        if let Err(e) = nginx_handler::test_config().await {
            if let Some(prev) = before {
                let _ = fs_atomic::write(&path, &prev, 0o644).await;
            }
            return Err(nginx_rejection(e));
        }
        let _ = tokio::fs::remove_dir(redirects::domain_dir(&domain)).await;
        exec::run("systemctl", ["reload", "nginx"]).await?;
        return get(State(state), Path(domain)).await;
    }

    let vhost_path = redirects::find_vhost(&domain).await?;
    let vhost_before = tokio::fs::read_to_string(&vhost_path)
        .await
        .map_err(AgentError::Io)?;
    let vhost_after = redirects::with_include(&vhost_before, &domain);
    let include = redirects::include_line(&domain);
    if !vhost_after.as_deref().unwrap_or(&vhost_before).contains(&include) {
        return Err(AgentError::Conflict(format!(
            "{} has no `server_name {domain};` line to attach the custom directives to",
            vhost_path.display()
        )));
    }

    let dir = redirects::domain_dir(&domain);
    let had_dir = tokio::fs::try_exists(&dir).await.unwrap_or(false);
    fs_atomic::ensure_dir(&dir, 0o755).await?;
    fs_atomic::write(&path, render(&text).as_bytes(), 0o644).await?;
    if let Some(ref v) = vhost_after {
        fs_atomic::write(&vhost_path, v.as_bytes(), 0o644).await?;
    }

    if let Err(e) = nginx_handler::test_config().await {
        match before {
            Some(prev) => {
                let _ = fs_atomic::write(&path, &prev, 0o644).await;
            }
            None => {
                let _ = fs_atomic::remove_if_exists(&path).await;
                if !had_dir {
                    let _ = tokio::fs::remove_dir(&dir).await;
                }
            }
        }
        if vhost_after.is_some() {
            let _ = fs_atomic::write(&vhost_path, vhost_before.as_bytes(), 0o644).await;
        }
        return Err(nginx_rejection(e));
    }
    exec::run("systemctl", ["reload", "nginx"]).await?;
    get(State(state), Path(domain)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balanced_blocks_and_braces_in_quotes_or_comments_pass_owner_2026_12_23() {
        let text = "client_max_body_size 100m;\n\
                    location /api/ {\n    proxy_read_timeout 600s;\n    if ($arg_x) { return 403; }\n}\n\
                    # a stray } in a comment\n\
                    add_header X-Test \"a } b\";\n\
                    rewrite \"^/(\\d{2})$\" /$1 last;";
        assert!(check_directives(text).is_ok());
        assert!(check_directives("rewrite ^/(\\d{2})$ /$1 last;").is_err());
    }

    #[test]
    fn text_that_closes_the_server_block_is_refused() {
        assert!(check_directives("}\nserver { listen 81; }").is_err());
        assert!(check_directives("location / {").is_err());
        assert!(check_directives("add_header X \"open;").is_err());
    }

    #[test]
    fn the_header_round_trips_and_line_endings_are_normalised() {
        let text = normalise("\r\ngzip on;\r\nclient_max_body_size 50m;  \r\n\r\n").unwrap();
        assert_eq!(text, "gzip on;\nclient_max_body_size 50m;");
        let file = render(&text);
        assert!(file.starts_with("# Managed by vps-panel"));
        assert!(file.ends_with("50m;\n"));
        assert_eq!(strip_header(&file).trim_end(), text);
    }

    #[test]
    fn oversized_or_binary_text_is_refused() {
        assert!(normalise(&"a".repeat(MAX_BYTES + 1)).is_err());
        assert!(normalise("gzip on;\0").is_err());
        assert_eq!(normalise("  \n\n").unwrap(), "");
    }

    #[test]
    fn nginx_errors_lose_the_timestamp_and_the_summary_line() {
        let stderr = "2026/12/09 12:19:41 [emerg] 7336#7336: duplicate location \"/\" in /etc/nginx/sites-enabled/site-demo.test:7\n\
                      nginx: configuration file /etc/nginx/nginx.conf test failed\n";
        assert_eq!(
            clean_nginx_error(stderr),
            "duplicate location \"/\" in /etc/nginx/sites-enabled/site-demo.test:7"
        );
        assert_eq!(
            clean_nginx_error("nginx: [emerg] unknown directive \"foo\" in /x.conf:3\n"),
            "unknown directive \"foo\" in /x.conf:3"
        );
    }

    #[test]
    fn directives_that_reach_files_as_root_are_refused() {
        for bad in [
            "access_log /etc/ld.so.preload;",
            "access_log /var/log/nginx/../../../etc/cron.d/x;",
            "location / { error_log /root/.ssh/authorized_keys; }",
            "\"access_log\" /etc/passwd;",
            "'error_log' /etc/x;",
            "ACCESS_LOG /etc/x;",
            "access_log;",
            "include /etc/shadow;",
            "client_body_temp_path /etc/sudoers.d;",
            "proxy_temp_path /etc;",
            "ssl_certificate_key /etc/shadow;",
            "ssl_password_file /etc/shadow;",
            "load_module /tmp/x.so;",
            "content_by_lua_block { os.execute('id') }",
            "perl_modules /tmp;",
            "js_import /tmp/x.js;",
            "if ($x) { access_log '/etc/x'; }",
            "add_header X a\"b; access_log /etc/pwn; add_header Y c\"d;",
            "add_header X a'b; } server { listen 81; } location /z { add_header Y c'd;",
        ] {
            assert!(check_directives(bad).is_err(), "{bad} was accepted");
            assert!(normalise(bad).is_err(), "{bad} was accepted by normalise");
        }
    }

    #[test]
    fn ordinary_directives_and_nginx_logs_pass() {
        for good in [
            "client_max_body_size 100m;\ngzip on;",
            "access_log off;",
            "access_log /var/log/nginx/shop.access.log combined;",
            "error_log /var/log/nginx/shop.error.log warn;",
            "error_log stderr;",
            "access_log syslog:server=127.0.0.1;",
            "location /api/ { proxy_read_timeout 600s; add_header X-A \"b; c\"; }",
            "# access_log /etc/x;\nadd_header X-Note \"access_log /etc/x\";",
            "ssl_protocols TLSv1.2 TLSv1.3;",
            "rewrite \"^/(\\d{2})$\" /$1 last;",
            "location ~ ^/a/(?<n>[0-9]+)$ { return 200 ${n}; }",
        ] {
            assert!(check_directives(good).is_ok(), "{good} was refused");
        }
    }

    fn words(text: &str) -> Vec<Vec<String>> {
        statements(text).unwrap().into_iter().map(|s| s.words).collect()
    }

    #[test]
    fn text_is_split_into_words_the_way_nginx_splits_it() {
        assert_eq!(
            words("index \"a\")#; access_log /etc/x;"),
            vec![vec!["index", "a", ")#"], vec!["access_log", "/etc/x"]]
        );
        assert_eq!(
            words("index 'a')b;#c\nif ($x ~ \"y\") { return 403; }"),
            vec![vec!["index", "a", ")b"], vec!["if", "($x", "~", "y", ")"], vec!["return", "403"]]
        );
        assert_eq!(words("set $a ${{b}};"), vec![vec!["set", "$a", "${{b}}"]]);
        assert_eq!(words("set $a b\\ c\\;d;"), vec![vec!["set", "$a", "b\\ c\\;d"]]);
        assert_eq!(words("add_header X a\"b;"), vec![vec!["add_header", "X", "a\"b"]]);
        for bad in ["index a", "index \"a", "index \"a\"b;", ";", "{", "index a }", "index a; }", "index a\\"] {
            assert!(statements(bad).is_err(), "{bad} was accepted");
        }
        let found = statements("gzip on;\n\nlocation /a {\n  types { text/a a; }\n}").unwrap();
        assert_eq!(found[1].line, 3);
        assert_eq!(found[2].inside.as_deref(), Some("location"));
        assert_eq!(found[3].inside.as_deref(), Some("types"));
        assert!(normalise("gzip on;\nindex \"a\"b;").unwrap_err().to_string().contains("line 2"));
    }

    #[test]
    fn only_known_directives_are_accepted() {
        for bad in [
            "index \"a\")#; access_log /etc/x;",
            "index 'a')#; include /etc/x;",
            "server_name panel.example.com;",
            "listen 127.0.0.1:8080;",
            "ssl_conf_command Certificate /etc/x;",
            "proxy_ssl_conf_command PrivateKey /etc/x;",
            "grpc_ssl_conf_command PrivateKey /etc/x;",
            "xslt_stylesheet /etc/x;",
            "types { include /etc/x; }",
            "types { text/html html; } include /etc/x;",
            "server { gzip on; }",
            "some_new_directive on;",
        ] {
            assert!(normalise(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn what_people_write_for_a_site_is_accepted() {
        for good in [
            "location ~* \\.(js|css|png|woff2?)$ { expires 30d; add_header Cache-Control \"public, immutable\"; access_log off; }",
            "location /ws { proxy_pass http://127.0.0.1:4000; proxy_http_version 1.1; proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection \"upgrade\"; proxy_read_timeout 1h; proxy_buffering off; }",
            "location ~ \\.php$ { fastcgi_split_path_info ^(.+\\.php)(/.+)$; fastcgi_pass unix:/run/php/php8.3-fpm.sock; fastcgi_index index.php; fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name; }",
            "auth_basic \"Private\"; auth_basic_user_file /etc/nginx/htpasswd;",
            "allow 10.0.0.0/8; deny all; satisfy any;",
            "if ($http_user_agent ~* \"(bot|crawl)\") { return 403; }",
            "if ($request_method = 'OPTIONS') { add_header Access-Control-Allow-Origin '*'; return 204; }",
            "error_page 404 /404.html; location = /404.html { root /var/www/site; internal; }",
            "location ^~ /files/ { alias /srv/drive/files/; autoindex on; }",
            "location @app { proxy_pass http://app:3000; } location /x { try_files $uri @app; }",
            "limit_except GET POST { deny all; }",
            "types { text/markdown md; application/wasm wasm; }",
            "set_real_ip_from 173.245.48.0/20; real_ip_header CF-Connecting-IP; real_ip_recursive on;",
            "gzip on; gzip_types text/css application/json; gzip_min_length 1k; brotli on;",
            "limit_req zone=api burst=20 nodelay; limit_rate 1m; client_body_timeout 30s;",
            "sub_filter 'a' 'b'; sub_filter_once off; server_tokens off; more_clear_headers Server;",
            "ssl_ciphers HIGH; ssl_session_tickets off; ssl_stapling on;",
            "location /auth { internal; proxy_pass http://127.0.0.1:9000/check; proxy_pass_request_body off; proxy_set_header Content-Length \"\"; }",
            "auth_request /auth; auth_request_set $user $upstream_http_x_user;",
            "location /rpc { grpc_pass grpc://127.0.0.1:50051; }",
        ] {
            if let Err(e) = normalise(good) {
                panic!("{good} was refused: {e}");
            }
        }
    }

    #[test]
    fn a_proxy_target_is_an_app_not_the_panel_or_nginx_itself() {
        let check = |body: &str| normalise(&format!("{body}\n"));
        for bad in [
            "http://127.0.0.1:10000",
            "http://localhost:10000/login",
            "http://127.0.0.1:010000",
            "http://[::ffff:127.0.0.1]:10000",
            "http://0.0.0.0:10000",
            "http://2130706433:10000",
            "http://127.1",
            "http://panel.example.com:10000",
            "http://127.0.0.1",
            "https://localhost./",
            "$scheme://127.0.0.1:10000",
            "http://127.0.0.1:1000$arg_x",
            "http://127.0.0.1$uri",
            "http://$host:3000",
            "$arg_to",
        ] {
            let text = format!("location /x {{ proxy_pass {bad}; }}");
            assert!(check(&text).is_err(), "{bad} was accepted");
        }
        for good in [
            "http://127.0.0.1:3000",
            "http://127.0.0.1:3000$request_uri",
            "http://127.0.0.1:3000$uri$is_args$args",
            "http://app$request_uri",
            "$scheme://127.0.0.1:8443",
            "http://10.0.0.5:10000",
            "https://api.example.com/v1/",
            "http://unix:/run/app.sock",
        ] {
            let text = format!("location /x {{ proxy_pass {good}; }}");
            assert!(check(&text).is_ok(), "{good} was refused");
        }
        let with = |set: &str| check(&format!("{set} location /x {{ proxy_pass $up; }}"));
        assert!(with("set $up http://127.0.0.1:3000;").is_ok());
        assert!(with("set $up http://127.0.0.1:3000; set $UP http://127.0.0.1:10000;").is_err());
        assert!(with("set $up $arg_x;").is_err());
        assert!(with("set $up http://127.0.0.1:3000; if ($uri ~ ^/(?<up>.+)$) { break; }").is_err());
        assert!(check("set $a 100; set $b 00; location /x { proxy_pass http://127.0.0.1:$a$b; }").is_err());
        assert!(check("set $a 30; set $b 00; location /x { proxy_pass http://127.0.0.1:$a$b; }").is_ok());
        assert_eq!(
            check_directives("location / { proxy_pass https://api.example.com; }").unwrap(),
            vec![("api.example.com".to_string(), 80)]
        );
    }

    #[test]
    fn lives_in_the_included_folder() {
        let path = conf_path("example.com");
        assert_eq!(path, PathBuf::from("/etc/nginx/vps-redirects/example.com/custom.conf"));
        assert!(redirects::include_line("example.com").contains("/etc/nginx/vps-redirects/example.com/*.conf"));
    }
}
