use super::{lookup_app, meant_to_run, VPS_APP_PREFIX};
use crate::exec;
use crate::ipc::tasks::TaskHandle;
use crate::state::AppState;

pub(crate) struct AfterUpdate {
    state: AppState,
    name: String,
    by_hand: bool,
    ran_before: bool,
}

impl AfterUpdate {
    pub(crate) async fn new(state: &AppState, name: &str, by_hand: bool) -> Self {
        let after = AfterUpdate {
            state: state.clone(),
            name: name.to_string(),
            by_hand,
            ran_before: false,
        };
        let ran_before = meant_to_run(&after.unit()).await;
        AfterUpdate { ran_before, ..after }
    }

    pub(crate) fn unit(&self) -> String {
        format!("{VPS_APP_PREFIX}{}.service", self.name)
    }

    pub(crate) fn ran_before(&self) -> bool {
        self.ran_before
    }

    async fn port(&self) -> Option<u16> {
        lookup_app(&self.state, &self.name).await.map(|(_, port, _)| port).filter(|p| *p != 0)
    }

    pub(crate) async fn still_wanted(&self) -> bool {
        self.port().await.is_some() && meant_to_run(&self.unit()).await
    }

    pub(crate) async fn port_to_start(&self, task: &TaskHandle) -> Option<u16> {
        let Some(port) = self.port().await else {
            task.log("app has no domain assigned - skipping restart");
            return None;
        };
        let unit = self.unit();
        let wanted = meant_to_run(&unit).await;
        if !starts(self.by_hand, self.ran_before, wanted) {
            task.log("the app is stopped, so it stays stopped: Start runs the new version");
            return None;
        }
        if !wanted {
            task.log("the app was stopped: starting it on the new version");
            let _ = exec::run("systemctl", ["enable", &unit]).await;
        }
        Some(port)
    }

    pub(crate) async fn stop_again(&self) -> &'static str {
        let _ = exec::run("systemctl", ["disable", "--now", &self.unit()]).await;
        "the previous version is back and the app is stopped, as it was before"
    }
}

fn starts(by_hand: bool, ran_before: bool, wanted_now: bool) -> bool {
    wanted_now || (by_hand && !ran_before)
}

#[cfg(test)]
mod tests {
    use super::starts;

    #[test]
    fn a_stopped_app_is_only_started_by_its_own_update() {
        assert!(starts(false, true, true));
        assert!(starts(true, true, true));
        assert!(starts(true, false, false), "Update on the app itself brings it back");
        assert!(!starts(false, false, false), "Update all leaves a stopped app stopped");
        assert!(!starts(true, true, false), "stopped while the update was building");
        assert!(!starts(false, true, false));
    }
}
