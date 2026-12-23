use crate::error::{AgentError, AgentResult};

pub fn validate_name(name: &str) -> AgentResult<()> {
    let re = regex::Regex::new(r"^[a-z0-9][a-z0-9-]{0,30}[a-z0-9]$").unwrap();
    if !re.is_match(name) {
        return Err(AgentError::Invalid(
            "name must be lowercase alphanumeric with hyphens, 2-32 chars".into(),
        ));
    }
    Ok(())
}

pub fn is_safe_subdomain(s: &str) -> bool {
    let re = regex::Regex::new(
        r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$",
    )
    .unwrap();
    re.is_match(s)
}

pub fn is_safe_folder_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 256 {
        return false;
    }
    let Some(rest) = p.strip_prefix("/var/www/").or_else(|| p.strip_prefix("/srv/drive/")) else {
        return false;
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return false;
    }
    if p.trim_end_matches('/') == crate::nginx_template::ACME_WEBROOT
        || p.starts_with(&format!("{}/", crate::nginx_template::ACME_WEBROOT))
    {
        return false;
    }
    p.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
}

pub fn validate_acme_email(email: &str) -> AgentResult<()> {
    let (local, domain) = email.split_once('@').ok_or_else(|| {
        AgentError::Invalid(format!(
            "ACME_EMAIL '{email}' is invalid: missing '@'. Set ACME_EMAIL in /etc/vps-panel/.env to a real address (e.g. you@yourdomain.com)."
        ))
    })?;
    if local.is_empty() {
        return Err(AgentError::Invalid(format!(
            "ACME_EMAIL '{email}' is invalid: empty local part."
        )));
    }
    if !domain.contains('.') {
        return Err(AgentError::Invalid(format!(
            "ACME_EMAIL '{email}' is invalid: domain '{domain}' has no dot. Let's Encrypt rejects single-label domains. Set ACME_EMAIL in /etc/vps-panel/.env to a real address (e.g. you@yourdomain.com), then `systemctl restart vps-panel-agent`."
        )));
    }
    if email.chars().any(char::is_whitespace) {
        return Err(AgentError::Invalid(format!(
            "ACME_EMAIL '{email}' is invalid: contains whitespace."
        )));
    }
    Ok(())
}

pub fn clean_exec_start(command: &str) -> AgentResult<String> {
    let refuse = |why: &str| Err(AgentError::Invalid(format!("start command: {why}")));
    if command.chars().any(char::is_control) {
        return refuse("it must be a single line with no control characters");
    }
    let command = command.trim();
    if command.is_empty() {
        return refuse("it must not be empty");
    }
    let program = command.trim_start_matches(['"', '\'']);
    if !program.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_')) {
        return refuse("it must start with the program to run, such as /usr/bin/npm start, with nothing in front of it");
    }
    let mut quote = None;
    let mut word_start = true;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if chars.next().is_none() {
                return refuse("it must not end with a backslash");
            }
            word_start = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ';' && word_start && chars.peek().is_none_or(|n| n.is_whitespace()) => {
                return refuse("it is one command, so it cannot hold a separate ; word");
            }
            None if c.is_whitespace() => {
                word_start = true;
                continue;
            }
            None => {}
        }
        word_start = false;
    }
    if quote.is_some() {
        return refuse("a quote in it is never closed");
    }
    Ok(command.to_string())
}

pub fn is_unit_path(path: &str) -> bool {
    !path
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\' | '%'))
}

#[cfg(test)]
mod tests {
    use super::{clean_exec_start, is_safe_folder_path, is_unit_path};

    #[test]
    fn ordinary_start_commands_are_kept_as_typed() {
        for ok in [
            "/usr/bin/npm start",
            "/usr/bin/npm run start -- -p 3000",
            "/usr/bin/node dist/main",
            "/usr/bin/node --max-old-space-size=512 server.js",
            "node server.js",
            "/usr/bin/env NODE_ENV=production node server.js",
            "/bin/bash -c \"npm run a && npm run b ; exec node .\"",
            "/bin/sh -c 'exec node server.js --port $PORT'",
            "\"/srv/apps/web/my server\" --flag",
            "/srv/apps/web/node_modules/.bin/next start -H 127.0.0.1",
            "/usr/bin/node a;b",
            "/usr/bin/node -e 1 \\; x",
        ] {
            assert_eq!(clean_exec_start(ok).unwrap(), ok);
        }
        assert_eq!(clean_exec_start("  /usr/bin/npm start ").unwrap(), "/usr/bin/npm start");
    }

    #[test]
    fn a_start_command_begins_with_the_program_itself() {
        for prefix in ["@", "-", ":", "+", "!", "!!", "|", "-+", "@!", "+:-", "%h", "$X", "~"] {
            for lead in ["", " ", "  ", "\"", "'", "\"\"", " \"\"'"] {
                let command = format!("{lead}{prefix}/usr/bin/node server.js");
                assert!(clean_exec_start(&command).is_err(), "{command:?} should be refused");
            }
        }
        assert!(clean_exec_start("\\x2f/usr/bin/node").is_err());
    }

    #[test]
    fn a_start_command_is_one_line_and_one_command() {
        for bad in [
            "",
            "   ",
            "/usr/bin/node a\nUser=x",
            "/usr/bin/node a\r",
            "\t/usr/bin/node",
            "/usr/bin/node a ; /usr/bin/node b",
            "/usr/bin/node a ;",
            "/usr/bin/node a\\",
            "/usr/bin/node \"a",
            "/usr/bin/node 'a",
        ] {
            assert!(clean_exec_start(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn folders_written_into_a_unit_are_one_plain_word() {
        assert!(is_unit_path("/srv/apps/web"));
        assert!(is_unit_path("/home/user/my-app_2/x.y"));
        for bad in ["/srv/apps/a b", "/srv/apps/a\tb", "/srv/apps/\"a\"", "/srv/apps/a\\", "/srv/apps/%h"] {
            assert!(!is_unit_path(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn folder_sites_only_under_var_www_or_drive() {
        assert!(is_safe_folder_path("/var/www/example.com"));
        assert!(is_safe_folder_path("/var/www/example.com/public/"));
        assert!(is_safe_folder_path("/srv/drive/sites/blog"));
        for bad in [
            "/", "/etc", "/var/www", "/var/www/", "/var/www/../etc", "/var/www//x",
            "/srv/apps/app", "/var/lib/vps-panel", "/var/www/vps-panel-acme",
            "/var/www/vps-panel-acme/x", "/var/www/a b", "var/www/x",
        ] {
            assert!(!is_safe_folder_path(bad), "{bad} should be refused");
        }
    }
}
