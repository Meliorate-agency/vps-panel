use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::ipc::TaskAccepted;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use std::future::Future;
use std::pin::Pin;

pub const TASK_KIND: &str = "system:server-reset";
const MAX_ITEMS: usize = 5000;

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct DbUserRef {
    pub user: String,
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SshKeyRef {
    pub user: String,
    pub fingerprint: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ResetPlan {
    pub cron_jobs: Vec<String>,
    pub apps: Vec<String>,
    pub apps_wipe_data: bool,
    pub sites: Vec<String>,
    pub mail_aliases: Vec<u32>,
    pub mailboxes: Vec<String>,
    pub dns_zones: Vec<String>,
    pub mariadb_databases: Vec<String>,
    pub mariadb_users: Vec<DbUserRef>,
    pub pg_databases: Vec<String>,
    pub pg_roles: Vec<String>,
    pub ssh_keys: Vec<SshKeyRef>,
    pub system_users: Vec<String>,
    pub quick_installs: Vec<String>,
    pub docker_prune: bool,
    pub server_snapshots: Vec<String>,
    pub backups: bool,
    pub drive: bool,
    pub trash: bool,
}

impl ResetPlan {
    fn item_count(&self) -> usize {
        self.cron_jobs.len()
            + self.apps.len()
            + self.sites.len()
            + self.mail_aliases.len()
            + self.mailboxes.len()
            + self.dns_zones.len()
            + self.mariadb_databases.len()
            + self.mariadb_users.len()
            + self.pg_databases.len()
            + self.pg_roles.len()
            + self.ssh_keys.len()
            + self.system_users.len()
            + self.quick_installs.len()
            + self.server_snapshots.len()
            + [self.docker_prune, self.backups, self.drive, self.trash]
                .iter()
                .filter(|b| **b)
                .count()
    }
}

fn check_plan(plan: &ResetPlan) -> AgentResult<()> {
    let n = plan.item_count();
    if n == 0 {
        return Err(AgentError::Invalid("nothing was selected to reset".into()));
    }
    if n > MAX_ITEMS {
        return Err(AgentError::Invalid(format!("too many items ({n}); the limit is {MAX_ITEMS}")));
    }
    for slug in &plan.quick_installs {
        if let Some(why) = super::quick_install::uninstall_refusal(slug) {
            return Err(AgentError::Invalid(why));
        }
    }
    Ok(())
}

pub async fn start(
    State(state): State<AppState>,
    Json(plan): Json<ResetPlan>,
) -> AgentResult<Json<TaskAccepted>> {
    check_plan(&plan)?;
    if let Some(id) = state.tasks.live_task_id(TASK_KIND) {
        return Err(AgentError::Conflict(format!("a server reset is already running (task {id})")));
    }
    for (prefix, what) in [
        ("snapshots.", "a server snapshot is being made, pulled or imported"),
        ("transfers.", "a transfer is being packed, installed or removed"),
        ("backups.", "a backup or restore is running"),
    ] {
        if state.tasks.any_live_with_prefix(prefix) {
            return Err(AgentError::Conflict(format!("{what}; wait for it to finish")));
        }
    }
    let task = state.tasks.create_alone(TASK_KIND, &["snapshots.", "transfers.", "backups.", TASK_KIND])?;
    let task_id = task.id.clone();
    tokio::spawn(async move {
        task.start();
        let log = |line: String| task.log(line);
        let failed = Box::pin(run(&state, &plan, &log)).await;
        if failed == 0 {
            task.log("Server reset finished: every selected item was removed.".to_string());
        } else {
            task.log(format!("Server reset finished with {failed} failed step(s); see the lines marked FAILED."));
        }
        task.finish(failed == 0);
    });
    Ok(Json(TaskAccepted { task_id }))
}

struct Steps<'a> {
    log: &'a (dyn Fn(String) + Sync),
    failed: usize,
}

impl Steps<'_> {
    fn section(&self, title: &str, count: usize) {
        if count > 0 {
            (self.log)(format!("== {title} ({count})"));
        }
    }

    fn step<'a, T, F>(&'a mut self, what: String, fut: F) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>
    where
        F: Future<Output = Result<T, String>> + Send + 'a,
    {
        Box::pin(async move {
            match fut.await {
                Ok(_) => (self.log)(format!("ok      {what}")),
                Err(e) => {
                    self.failed += 1;
                    (self.log)(format!("FAILED  {what}: {e}"));
                }
            }
        })
    }
}

fn s<T>(r: AgentResult<T>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

pub async fn run(state: &AppState, plan: &ResetPlan, log: &(dyn Fn(String) + Sync)) -> usize {
    use super::*;
    let mut st = Steps { log, failed: 0 };

    st.section("Cron jobs", plan.cron_jobs.len());
    for id in &plan.cron_jobs {
        st.step(format!("cron job {id}"), async { s(cron::delete(Path(id.clone())).await) }).await;
    }

    st.section("Apps", plan.apps.len());
    for name in &plan.apps {
        let q = apps::DeleteQuery { wipe: plan.apps_wipe_data };
        st.step(format!("app {name}"), async {
            let deleted = s(apps::delete(State(state.clone()), Path(name.clone()), Query(q)).await)?;
            match &deleted.folder_kept {
                Some(why) => Err(format!("the app was removed, but its folder is still there: {why}")),
                None => Ok(()),
            }
        })
        .await;
    }

    st.section("Domains (nginx sites)", plan.sites.len());
    for d in &plan.sites {
        st.step(format!("site {d}"), async { s(sites::delete(State(state.clone()), Path(d.clone())).await) })
            .await;
    }

    st.section("Mail forwarders", plan.mail_aliases.len());
    for id in &plan.mail_aliases {
        st.step(format!("forwarder #{id}"), async {
            s(mail_aliases::delete(State(state.clone()), Path(*id)).await)
        })
        .await;
    }

    st.section("Mailboxes", plan.mailboxes.len());
    for m in &plan.mailboxes {
        st.step(format!("mailbox {m}"), async {
            s(mail::delete_mailbox(State(state.clone()), Path(m.clone())).await)
        })
        .await;
    }

    st.section("DNS zones", plan.dns_zones.len());
    for z in &plan.dns_zones {
        st.step(format!("zone {z}"), async { s(dns::delete_zone(State(state.clone()), Path(z.clone())).await) })
            .await;
    }

    st.section("MariaDB databases", plan.mariadb_databases.len());
    for d in &plan.mariadb_databases {
        st.step(format!("database {d}"), async {
            s(databases::delete_database(State(state.clone()), Path(d.clone())).await)
        })
        .await;
    }

    st.section("MariaDB users", plan.mariadb_users.len());
    for u in &plan.mariadb_users {
        let label = match &u.host {
            Some(h) => format!("user {}@{h}", u.user),
            None => format!("user {}", u.user),
        };
        let q = databases::DeleteUserQuery { host: u.host.clone() };
        st.step(label, async {
            s(databases::delete_user(State(state.clone()), Path(u.user.clone()), Query(q)).await)
        })
        .await;
    }

    st.section("PostgreSQL databases", plan.pg_databases.len());
    for d in &plan.pg_databases {
        st.step(format!("database {d}"), async { s(postgres::delete_database(Path(d.clone())).await) }).await;
    }

    st.section("PostgreSQL roles", plan.pg_roles.len());
    for r in &plan.pg_roles {
        st.step(format!("role {r}"), async { s(postgres::delete_role(Path(r.clone())).await) }).await;
    }

    st.section("SSH keys", plan.ssh_keys.len());
    for k in &plan.ssh_keys {
        let q = ssh::RemoveKeyQuery { user: k.user.clone(), purge_keypair: None, force: false };
        st.step(format!("key {} of {}", k.fingerprint, k.user), async {
            s(ssh::remove(Path(k.fingerprint.clone()), Query(q)).await)
        })
        .await;
    }

    st.section("System users", plan.system_users.len());
    for u in &plan.system_users {
        let q = system::DeleteSystemUserQuery { remove_home: true, force: false };
        st.step(format!("user {u} and its home folder"), async {
            s(system::delete_system_user(Path(u.clone()), Query(q)).await)
        })
        .await;
    }

    let mut installs: Vec<&String> = plan.quick_installs.iter().collect();
    installs.sort_by_key(|slug| match slug.as_str() {
        "pgvector" => 0,
        "postgresql" => 1,
        "docker" => 3,
        _ => 0,
    });
    let docker_last = installs.iter().any(|s| s.as_str() == "docker");
    st.section("One-click installs", installs.len());
    for slug in installs.iter().filter(|s| s.as_str() != "docker") {
        st.step(format!("uninstall {slug}"), quick_install::uninstall(slug, log)).await;
    }

    if plan.docker_prune {
        st.section("Docker cleanup", 1);
        st.step("unused Docker images, containers, volumes and build cache".to_string(), docker_prune()).await;
    }

    if docker_last {
        st.step("uninstall docker".to_string(), quick_install::uninstall("docker", log)).await;
    }

    st.section("Server snapshots", plan.server_snapshots.len());
    for name in &plan.server_snapshots {
        st.step(format!("snapshot {name}"), async {
            s(server_snapshots::delete(State(state.clone()), Path(name.clone())).await)
        })
        .await;
    }

    if plan.backups {
        st.section("Backups", 1);
        st.step("every backup snapshot in the restic repository".to_string(), async {
            s(backups::forget_all(state).await).map(|n| log(format!("  forgot {n} snapshot(s)")))
        })
        .await;
    }

    if plan.drive {
        st.section("Drive", 1);
        st.step(format!("everything in {}", files::DRIVE_DIR), empty_dir(files::DRIVE_DIR)).await;
    }

    if plan.trash {
        st.section("Trash", 1);
        st.step("empty the file trash".to_string(), async { s(files::trash_empty().await) }).await;
    }

    st.failed
}

async fn docker_prune() -> Result<(), String> {
    if exec::run("docker", ["info", "--format", "{{.ServerVersion}}"]).await.is_err() {
        return Ok(());
    }
    s(exec::run("docker", ["system", "prune", "-a", "-f", "--volumes"]).await).map(|_| ())
}

async fn empty_dir(dir: &str) -> Result<(), String> {
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let mut problems = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        let path = e.path();
        let is_dir = tokio::fs::symlink_metadata(&path).await.map(|m| m.is_dir()).unwrap_or(false);
        let res = if is_dir {
            tokio::fs::remove_dir_all(&path).await
        } else {
            tokio::fs::remove_file(&path).await
        };
        if let Err(err) = res {
            problems.push(format!("{}: {err}", path.display()));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_plan_is_refused() {
        assert!(check_plan(&ResetPlan::default()).is_err());
    }

    #[test]
    fn core_packages_are_refused() {
        let plan = ResetPlan { quick_installs: vec!["nginx".into()], ..Default::default() };
        assert!(check_plan(&plan).is_err());
        let plan = ResetPlan { quick_installs: vec!["mariadb".into()], ..Default::default() };
        assert!(check_plan(&plan).is_err());
        let plan = ResetPlan { quick_installs: vec!["nope".into()], ..Default::default() };
        assert!(check_plan(&plan).is_err());
    }

    #[test]
    fn a_plan_with_items_passes() {
        let plan = ResetPlan { trash: true, quick_installs: vec!["redis".into()], ..Default::default() };
        assert!(check_plan(&plan).is_ok());
        assert_eq!(plan.item_count(), 2);
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(serde_json::from_str::<ResetPlan>(r#"{"everything":true}"#).is_err());
        assert!(serde_json::from_str::<ResetPlan>(r#"{"trash":true}"#).is_ok());
    }
}
