use crate::error::{AgentError, AgentResult};
use crate::handlers::sites::vhost_serves_name;
use std::path::Path;

const PANEL_VHOST: &str = "vps-panel.conf";
const SITE_PREFIX: &str = "site-";

pub(crate) async fn refuse_taken_name(panel_host: &str, app: &str, subdomain: &str) -> AgentResult<()> {
    let live = crate::handlers::system::current_panel_host().await;
    if is_panel_name(&[panel_host, &live], subdomain) {
        return Err(AgentError::Invalid(format!(
            "{subdomain} is the address of this panel, so an app cannot use it"
        )));
    }
    refuse_taken_in(Path::new("/etc/nginx"), app, subdomain).await
}

fn is_panel_name(hosts: &[&str], subdomain: &str) -> bool {
    hosts
        .iter()
        .map(|h| h.trim())
        .any(|h| !h.is_empty() && h.eq_ignore_ascii_case(subdomain))
}

async fn refuse_taken_in(nginx: &Path, app: &str, subdomain: &str) -> AgentResult<()> {
    let (available, enabled) = (nginx.join("sites-available"), nginx.join("sites-enabled"));
    if available.join(format!("{SITE_PREFIX}{subdomain}")).exists() {
        return Ok(());
    }
    let mut published = false;
    for folder in [&available, &enabled] {
        let Ok(vhost) = tokio::fs::read(folder.join(subdomain)).await else {
            continue;
        };
        if !belongs_to(&String::from_utf8_lossy(&vhost), app) {
            return Err(AgentError::Conflict(format!(
                "{subdomain} is already used by something else on this server - pick another domain, \
                 or free this one on /domains first"
            )));
        }
        published = true;
    }
    if published {
        return Ok(());
    }
    if subdomain == PANEL_VHOST || subdomain.starts_with(SITE_PREFIX) {
        return Err(AgentError::Invalid(format!(
            "{subdomain} is a name this server keeps for its own files - add it as a site on /domains first, \
             or pick another domain"
        )));
    }
    let Ok(mut entries) = tokio::fs::read_dir(&enabled).await else {
        return Ok(());
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(vhost) = tokio::fs::read(entry.path()).await else {
            continue;
        };
        let vhost = String::from_utf8_lossy(&vhost);
        if !belongs_to(&vhost, app) && vhost_serves_name(&vhost, subdomain) {
            return Err(AgentError::Conflict(format!(
                "{subdomain} is already served by {} on this server - pick another domain",
                entry.file_name().to_string_lossy()
            )));
        }
    }
    Ok(())
}

fn belongs_to(vhost: &str, app: &str) -> bool {
    vhost.lines().next().map(str::trim) == Some(format!("# vps-app:{app}").as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_s_own_address_is_never_an_app_s() {
        assert!(is_panel_name(&["panel.example.com", ""], "panel.example.com"));
        assert!(is_panel_name(&["", "Panel.Example.com "], "panel.example.com"));
        assert!(!is_panel_name(&["panel.example.com", ""], "shop.example.com"));
        assert!(!is_panel_name(&["", ""], ""));
    }

    #[tokio::test]
    async fn a_name_something_else_serves_is_refused_and_an_app_s_own_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let nginx = dir.path();
        for folder in ["sites-available", "sites-enabled"] {
            std::fs::create_dir(nginx.join(folder)).unwrap();
        }
        let put = |file: &str, body: &str| std::fs::write(nginx.join(file), body).unwrap();
        put("sites-available/shop.example.com", "# vps-app:shop\nserver {\n    server_name shop.example.com;\n}\n");
        put("sites-enabled/shop.example.com", "# vps-app:shop\nserver {\n    server_name shop.example.com;\n}\n");
        put("sites-enabled/other", "server {\n\tserver_name  one.example.com TWO.example.com;\n}\n");
        put("sites-available/site-blog.example.com", "server { }\n");
        put("sites-available/mail.example.com", "# vps-acme-helper: x\n");

        for free in ["new.example.com", "shop.example.com", "blog.example.com"] {
            assert!(refuse_taken_in(nginx, "shop", free).await.is_ok(), "{free}");
        }
        for taken in [
            "one.example.com",
            "two.example.com",
            "mail.example.com",
            "vps-panel.conf",
            "site-new.example.com",
        ] {
            assert!(refuse_taken_in(nginx, "shop", taken).await.is_err(), "{taken}");
        }
        assert!(refuse_taken_in(nginx, "blog", "shop.example.com").await.is_err());
    }
}
