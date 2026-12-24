use super::{app_systemctl, docker_apps, is_up, unit_port, unit_prop, verify_app_up, ArtifactSnapshot, BIND_WAIT};
use crate::error::{AgentError, AgentResult};
use crate::exec;
use crate::fs_atomic;
use crate::handlers::agent_env::env_lock;
use crate::ipc::tasks::TaskHandle;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) const NEW_SETTINGS_KEPT: &str = "The app is stopped and its settings are kept";

struct Kept {
    path: PathBuf,
    saved: Option<(Vec<u8>, u32, u32)>,
}

struct WrittenEnv {
    path: PathBuf,
    body: Option<Vec<u8>>,
}

pub(crate) struct PreviousVersion {
    unit: String,
    files: Vec<Kept>,
    env: WrittenEnv,
    port: Option<u16>,
    pub(crate) existed: bool,
    pub(crate) running: bool,
    enabled: bool,
}

impl PreviousVersion {
    pub(crate) async fn read(unit: &str, unit_path: &Path, env_path: &Path, others: &[&Path]) -> Self {
        let mut found = Self::read_files(unit, unit_path, env_path, others).await;
        found.running = found.existed && is_up(unit).await;
        found.enabled = found.existed && unit_prop(unit, "UnitFileState").await.starts_with("enabled");
        found
    }

    async fn read_files(unit: &str, unit_path: &Path, env_path: &Path, others: &[&Path]) -> Self {
        let mut files = Vec::new();
        for path in [&unit_path, &env_path].into_iter().chain(others) {
            let body = tokio::fs::read(path).await.ok();
            let meta = tokio::fs::metadata(path).await.ok();
            files.push(Kept {
                path: path.to_path_buf(),
                saved: body.zip(meta).map(|(body, m)| (body, m.mode() & 0o777, m.gid())),
            });
        }
        let unit_body = files[0].saved.as_ref().map(|(body, _, _)| String::from_utf8_lossy(body));
        PreviousVersion {
            unit: unit.to_string(),
            env: WrittenEnv { path: env_path.to_path_buf(), body: None },
            port: unit_body.as_deref().and_then(unit_port),
            existed: unit_body.is_some(),
            running: false,
            enabled: false,
            files,
        }
    }

    pub(crate) fn goes_back(&self, new_port: u16) -> bool {
        self.existed && (self.running || self.port != Some(new_port))
    }

    pub(crate) fn wrote_env(&mut self, body: Option<Vec<u8>>) {
        self.env.body = body;
    }

    async fn put_files_back(&self) -> AgentResult<()> {
        let _env = env_lock().await;
        let env_now = tokio::fs::read(&self.env.path).await.ok();
        for file in &self.files {
            if file.path == self.env.path && (self.env.body.is_none() || env_now != self.env.body) {
                continue;
            }
            match &file.saved {
                Some((body, mode, gid)) => {
                    fs_atomic::write(&file.path, body, *mode).await?;
                    if *gid != 0 {
                        fs_atomic::chown_blocking(&file.path, 0, *gid)?;
                    }
                }
                None => fs_atomic::remove_if_exists(&file.path).await?,
            }
        }
        Ok(())
    }

    pub(crate) async fn undo_deploy(
        &self,
        error: AgentError,
        new_port: u16,
        keep_unit: bool,
        snapshot: Option<&ArtifactSnapshot>,
        task: &TaskHandle,
    ) -> AgentError {
        if self.goes_back(new_port) {
            task.log("the deploy failed: putting the previous version back");
            let checkout = match snapshot {
                Some(snapshot) => snapshot.restore(task).await.checkout.sentence(),
                None => "",
            };
            let end = self.put_back(false, task).await;
            return AgentError::Other(anyhow::anyhow!("{error}; {end}{checkout}"));
        }
        if let Some(snapshot) = snapshot {
            snapshot.discard().await;
        }
        self.stop_new_version(error, keep_unit).await
    }

    pub(crate) async fn stop_new_version(&self, error: AgentError, keep_unit: bool) -> AgentError {
        let _ = exec::run("systemctl", ["disable", "--now", &self.unit]).await;
        if !keep_unit {
            super::rollback_unit(&self.files[0].path).await;
            return error;
        }
        AgentError::Other(anyhow::anyhow!(
            "{error}. {NEW_SETTINGS_KEPT}: fix the problem and Deploy again"
        ))
    }

    pub(crate) async fn put_back(&self, docker: bool, task: &TaskHandle) -> String {
        if let Err(e) = self.put_files_back().await {
            task.log(format!("could not put the previous settings back: {e}"));
            let _ = exec::run("systemctl", ["disable", "--now", &self.unit]).await;
            return "its previous settings could not be put back, so it is stopped - deploy it again".into();
        }
        let _ = exec::run("systemctl", ["daemon-reload"]).await;
        if !self.enabled {
            let _ = exec::run("systemctl", ["disable", &self.unit]).await;
        }
        let Some(port) = self.port.filter(|_| self.running) else {
            let _ = exec::run("systemctl", ["stop", &self.unit]).await;
            return "the previous settings are back, and the app stays stopped as it was before".into();
        };
        task.log(format!("restarting {} the way it was", self.unit));
        let _ = app_systemctl(&["restart"], &self.unit).await;
        let up = if docker {
            docker_apps::verify_up(&self.unit, port).await
        } else {
            verify_app_up(&self.unit, port, BIND_WAIT).await
        };
        match up {
            Ok(()) => "the previous version is running again".into(),
            Err(e) => format!("the previous version did not come back up either: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_deploy_that_failed_leaves_the_settings_it_found() {
        let dir = tempfile::tempdir().unwrap();
        let (unit, env, spec) = (dir.path().join("u.service"), dir.path().join("u.env"), dir.path().join("u.json"));
        std::fs::write(&unit, "[Service]\nEnvironment=PORT=3001\n").unwrap();
        std::fs::write(&env, "A=1\n").unwrap();
        let mut before = PreviousVersion::read_files("u.service", &unit, &env, &[&spec]).await;
        assert!(before.existed);
        assert!(!before.goes_back(3001), "a stopped app on the same port keeps the new settings to fix");
        assert!(before.goes_back(3002), "the panel keeps the old port, so the unit does too");
        before.running = true;
        assert!(before.goes_back(3001));

        std::fs::write(&unit, "[Service]\nEnvironment=PORT=3002\n").unwrap();
        std::fs::write(&env, "A=2\n").unwrap();
        std::fs::write(&spec, "{}").unwrap();
        before.wrote_env(Some(b"A=2\n".to_vec()));
        before.put_files_back().await.unwrap();
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), "[Service]\nEnvironment=PORT=3001\n");
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "A=1\n");
        assert!(!spec.exists());
    }

    #[tokio::test]
    async fn a_first_deploy_has_nothing_to_go_back_to() {
        let dir = tempfile::tempdir().unwrap();
        let before =
            PreviousVersion::read_files("u.service", &dir.path().join("u.service"), &dir.path().join("u.env"), &[]).await;
        assert!(!before.existed);
        assert!(!before.goes_back(3001));
    }

    #[tokio::test]
    async fn a_variable_saved_during_a_failed_deploy_stays_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (unit, env) = (dir.path().join("u.service"), dir.path().join("u.env"));
        std::fs::write(&unit, "[Service]\n").unwrap();
        for wrote in [None, Some(b"A=2\n".to_vec())] {
            std::fs::write(&env, "A=1\n").unwrap();
            let mut before = PreviousVersion::read_files("u.service", &unit, &env, &[]).await;
            before.wrote_env(wrote);
            std::fs::write(&env, "A=2\nLATER=1\n").unwrap();
            before.put_files_back().await.unwrap();
            assert_eq!(std::fs::read_to_string(&env).unwrap(), "A=2\nLATER=1\n");
        }
    }

    #[test]
    fn the_panel_knows_the_sentence_that_says_the_new_settings_stay() {
        let panel = include_str!("../../../../src/lib/appRows.ts");
        assert!(panel.contains(&format!("\"{NEW_SETTINGS_KEPT}\"")));
    }
}
