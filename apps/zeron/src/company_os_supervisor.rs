//! Observable Company OS stack supervision contract.
//!
//! Process and health probes live in `main`; this module converts those
//! observations into stable states and safe user actions. It deliberately owns
//! no child process, which keeps the contract testable without mocking internal
//! transitions.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeOwnership {
    Attached,
    SourceLauncher,
    PackagedService,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeState {
    Installing,
    Healthy,
    Degraded,
    Stopped,
    Blocked,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SupervisorAction {
    Retry,
    Restart,
    OpenDocker,
    ViewDetails,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SupervisorSnapshot {
    pub state: RuntimeState,
    pub ownership: RuntimeOwnership,
    pub issue_code: Option<&'static str>,
    pub actions: &'static [SupervisorAction],
    /// Whether quitting the UI may terminate the supervised process.
    pub stop_on_ui_exit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SupervisorFailure {
    pub message: String,
    pub snapshot: SupervisorSnapshot,
}

impl SupervisorFailure {
    pub(crate) fn docker_missing(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            snapshot: SupervisorSnapshot::docker_missing(),
        }
    }

    pub(crate) fn installer(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            snapshot: SupervisorSnapshot::installer_failed(),
        }
    }
}

impl SupervisorSnapshot {
    pub(crate) fn attached_healthy() -> Self {
        Self {
            state: RuntimeState::Healthy,
            ownership: RuntimeOwnership::Attached,
            issue_code: None,
            actions: &[],
            stop_on_ui_exit: false,
        }
    }

    pub(crate) fn source_starting() -> Self {
        Self {
            state: RuntimeState::Installing,
            ownership: RuntimeOwnership::SourceLauncher,
            issue_code: None,
            actions: &[SupervisorAction::ViewDetails],
            stop_on_ui_exit: true,
        }
    }

    pub(crate) fn packaged_starting() -> Self {
        Self {
            state: RuntimeState::Installing,
            ownership: RuntimeOwnership::PackagedService,
            issue_code: None,
            actions: &[SupervisorAction::ViewDetails],
            stop_on_ui_exit: false,
        }
    }

    pub(crate) fn healthy(mut self) -> Self {
        self.state = RuntimeState::Healthy;
        self.issue_code = None;
        self.actions = &[];
        self
    }

    pub(crate) fn docker_missing() -> Self {
        Self {
            state: RuntimeState::Blocked,
            ownership: RuntimeOwnership::PackagedService,
            issue_code: Some("docker_missing"),
            actions: &[SupervisorAction::OpenDocker, SupervisorAction::Retry],
            stop_on_ui_exit: false,
        }
    }

    pub(crate) fn installer_failed() -> Self {
        Self {
            state: RuntimeState::Failed,
            ownership: RuntimeOwnership::PackagedService,
            issue_code: Some("installer_failed"),
            actions: &[SupervisorAction::Retry, SupervisorAction::ViewDetails],
            stop_on_ui_exit: false,
        }
    }

    pub(crate) fn health_timeout(ownership: RuntimeOwnership) -> Self {
        Self {
            state: RuntimeState::Degraded,
            ownership,
            issue_code: Some("api_unavailable"),
            actions: &[SupervisorAction::Restart, SupervisorAction::ViewDetails],
            stop_on_ui_exit: ownership == RuntimeOwnership::SourceLauncher,
        }
    }

    pub(crate) fn launcher_exited() -> Self {
        Self {
            state: RuntimeState::Failed,
            ownership: RuntimeOwnership::SourceLauncher,
            issue_code: Some("installer_failed"),
            actions: &[SupervisorAction::Restart, SupervisorAction::ViewDetails],
            stop_on_ui_exit: false,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn stopped(ownership: RuntimeOwnership) -> Self {
        Self {
            state: RuntimeState::Stopped,
            ownership,
            issue_code: Some("api_unavailable"),
            actions: &[SupervisorAction::Restart, SupervisorAction::ViewDetails],
            stop_on_ui_exit: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_supervisor_states_offer_only_safe_repair_actions() {
        let missing = SupervisorSnapshot::docker_missing();
        assert_eq!(missing.state, RuntimeState::Blocked);
        assert_eq!(missing.issue_code, Some("docker_missing"));
        assert_eq!(
            missing.actions,
            &[SupervisorAction::OpenDocker, SupervisorAction::Retry]
        );

        let failed = SupervisorSnapshot::installer_failed();
        assert_eq!(failed.state, RuntimeState::Failed);
        assert_eq!(
            failed.actions,
            &[SupervisorAction::Retry, SupervisorAction::ViewDetails]
        );

        let timed_out = SupervisorSnapshot::health_timeout(RuntimeOwnership::PackagedService);
        assert_eq!(timed_out.state, RuntimeState::Degraded);
        assert_eq!(
            timed_out.actions,
            &[SupervisorAction::Restart, SupervisorAction::ViewDetails]
        );
    }

    #[test]
    fn ownership_controls_ui_exit_without_claiming_an_attached_stack() {
        let attached = SupervisorSnapshot::attached_healthy();
        assert_eq!(attached.ownership, RuntimeOwnership::Attached);
        assert!(!attached.stop_on_ui_exit);

        let source = SupervisorSnapshot::source_starting();
        assert!(source.stop_on_ui_exit);
        assert_eq!(
            SupervisorSnapshot::launcher_exited().state,
            RuntimeState::Failed
        );

        let packaged = SupervisorSnapshot::packaged_starting().healthy();
        assert_eq!(packaged.ownership, RuntimeOwnership::PackagedService);
        assert!(
            !packaged.stop_on_ui_exit,
            "the installed stack must outlive the UI"
        );
    }
}
