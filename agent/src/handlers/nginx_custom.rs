use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::nginx as nginx_handler;
use crate::handlers::redirects;
use crate::state::AppState;
use crate::validate::is_safe_subdomain;
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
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
    check_braces(&text)?;
    check_directives(&text)?;
    Ok(text)
}

const LOG_DIR: &str = "/var/log/nginx/";

const REFUSED: &[&str] = &[
    "include",
    "load_module",
    "pid",
    "user",
    "env",
    "lock_file",
    "working_directory",
    "ssl_certificate",
    "ssl_certificate_key",
    "ssl_trusted_certificate",
    "ssl_client_certificate",
    "ssl_crl",
    "ssl_dhparam",
    "ssl_password_file",
    "ssl_session_ticket_key",
    "ssl_stapling_file",
    "ssl_ecdh_curve",
    "ssl_engine",
    "proxy_ssl_certificate",
    "proxy_ssl_certificate_key",
    "proxy_ssl_password_file",
    "proxy_ssl_trusted_certificate",
    "proxy_ssl_crl",
    "grpc_ssl_certificate",
    "grpc_ssl_certificate_key",
    "grpc_ssl_password_file",
    "grpc_ssl_trusted_certificate",
    "grpc_ssl_crl",
    "uwsgi_ssl_certificate",
    "uwsgi_ssl_certificate_key",
    "uwsgi_ssl_password_file",
    "uwsgi_ssl_trusted_certificate",
    "uwsgi_ssl_crl",
    "google_perftools_profiles",
];

fn refused_directive(name: &str) -> bool {
    REFUSED.contains(&name)
        || name.ends_with("_temp_path")
        || name.ends_with("_cache_path")
        || name.starts_with("perl")
        || name.starts_with("js_")
        || name.starts_with("lua_")
        || name.contains("_by_lua")
        || name.starts_with("ssl_")
            && (name.ends_with("_file") || name.ends_with("_key") || name.ends_with("_certificate"))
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

pub fn statements(text: &str) -> AgentResult<Vec<Vec<String>>> {
    let bytes = text.as_bytes();
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut depth: i64 = 0;
    let mut i = 0;
    let unexpected = |what: &str| AgentError::Invalid(format!("custom directives have an unexpected {what}"));
    while i < bytes.len() {
        let c = bytes[i];
        if is_space(c) {
            i += 1;
            continue;
        }
        match c {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b';' | b'{' | b'}' => {
                if c == b'}' && !words.is_empty() {
                    return Err(unexpected("`}`"));
                }
                if c != b'}' && words.is_empty() {
                    return Err(unexpected(if c == b';' { "`;`" } else { "`{`" }));
                }
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
                if c == b'{' {
                    depth += 1;
                } else if c == b'}' {
                    depth -= 1;
                    if depth < 0 {
                        return Err(unexpected("`}` that would close the server block"));
                    }
                }
                i += 1;
            }
            b'"' | b'\'' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != c {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(unexpected("unclosed quote"));
                }
                words.push(unescape(&bytes[start..i]));
                i += 1;
                if i < bytes.len() && !is_space(bytes[i]) && !matches!(bytes[i], b';' | b'{' | b')') {
                    return Err(unexpected("character right after a closing quote"));
                }
                if i < bytes.len() && bytes[i] == b')' {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                let mut variable = false;
                while i < bytes.len() {
                    let ch = bytes[i];
                    if ch == b'{' && variable {
                        variable = false;
                        i += 1;
                        continue;
                    }
                    variable = false;
                    if ch == b'\\' {
                        i += 2;
                        continue;
                    }
                    if ch == b'$' {
                        variable = true;
                        i += 1;
                        continue;
                    }
                    if is_space(ch) || ch == b';' || ch == b'{' {
                        break;
                    }
                    i += 1;
                }
                let end = i.min(bytes.len());
                words.push(unescape(&bytes[start..end]));
            }
        }
    }
    if !words.is_empty() {
        out.push(words);
    }
    if depth != 0 {
        return Err(unexpected("block that is not closed"));
    }
    Ok(out)
}

pub fn check_directives(text: &str) -> AgentResult<()> {
    for words in statements(text)? {
        let name = words[0].to_ascii_lowercase();
        if refused_directive(&name) {
            return Err(AgentError::Invalid(format!(
                "`{name}` is not allowed in custom directives: it makes nginx, which starts as root, \
                 read, write or load files outside the site"
            )));
        }
        if name == "access_log" || name == "error_log" {
            let target = words.get(1).map(String::as_str).unwrap_or("");
            if !log_target_allowed(target) {
                return Err(AgentError::Invalid(format!(
                    "`{name}` may only write under {LOG_DIR} (or be `off`, `stderr` or `syslog:`): \
                     nginx opens log files as root"
                )));
            }
        }
    }
    Ok(())
}

pub fn check_braces(text: &str) -> AgentResult<()> {
    let bytes = text.as_bytes();
    let mut depth: i64 = 0;
    let mut line = 1usize;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\n' => line += 1,
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'\\' => i += 1,
            b'"' | b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != c {
                    if bytes[i] == b'\\' {
                        i += 1;
                    } else if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(AgentError::Invalid(
                        "custom directives have an unclosed quote".into(),
                    ));
                }
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return Err(AgentError::Invalid(format!(
                        "line {line}: this `}}` would close the site's server block; \
                         custom directives must stay inside it"
                    )));
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(AgentError::Invalid(format!(
            "custom directives open {depth} more `{{` than they close"
        )));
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

fn refuse_panel_host(state: &AppState, domain: &str) -> AgentResult<()> {
    if !state.config.panel_host.is_empty() && domain.eq_ignore_ascii_case(&state.config.panel_host) {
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
    refuse_panel_host(&state, &domain)?;
    let text = normalise(&req.directives)?;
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
    fn balanced_blocks_and_braces_in_quotes_or_comments_pass() {
        let text = "client_max_body_size 100m;\n\
                    location /api/ {\n    proxy_read_timeout 600s;\n    if ($arg_x) { return 403; }\n}\n\
                    # a stray } in a comment\n\
                    add_header X-Test \"a } b\";\n\
                    rewrite ^/(\\d{2})$ /$1 last;";
        assert!(check_braces(text).is_ok());
    }

    #[test]
    fn text_that_closes_the_server_block_is_refused() {
        assert!(check_braces("}\nserver { listen 81; }").is_err());
        assert!(check_braces("location / {").is_err());
        assert!(check_braces("add_header X \"open;").is_err());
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

    #[test]
    fn lives_in_the_included_folder() {
        let path = conf_path("example.com");
        assert_eq!(path, PathBuf::from("/etc/nginx/vps-redirects/example.com/custom.conf"));
        assert!(redirects::include_line("example.com").contains("/etc/nginx/vps-redirects/example.com/*.conf"));
    }
}
