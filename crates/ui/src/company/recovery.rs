//! Plain-language recovery for guided first run.
//!
//! Raw transport/process errors are classified before they reach this module.
//! Copy here must remain actionable without asking a customer to use a shell.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryAction {
    Retry,
    RestartRuntime,
    OpenDocker,
    EditCompanyName,
    SignInAgain,
    RequestAccess,
    ConnectProvider,
    ChooseModel,
    RetryModelTest,
    ReviewReason,
    RetryProof,
    Reconnect,
    RefreshReceipt,
    ContinueWaiting,
    OpenActivity,
    ContactSupport,
}

impl RecoveryAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Retry => "Try again",
            Self::RestartRuntime => "Restart Company OS",
            Self::OpenDocker => "Open Docker Desktop",
            Self::EditCompanyName => "Edit company name",
            Self::SignInAgain => "Open Company OS workspace",
            Self::RequestAccess => "Open Company OS workspace",
            Self::ConnectProvider => "Connect a model provider",
            Self::ChooseModel => "Choose another model",
            Self::RetryModelTest => "Test the model again",
            Self::ReviewReason => "Review the reason",
            Self::RetryProof => "Retry the proof task",
            Self::Reconnect => "Reconnect",
            Self::RefreshReceipt => "Refresh receipt",
            Self::ContinueWaiting => "Keep waiting",
            Self::OpenActivity => "Open activity",
            Self::ContactSupport => "Copy support details",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstRunFailure {
    DockerMissing,
    InstallerFailed,
    ApiUnavailable,
    DatabaseUnavailable,
    CompanyNameRejected,
    PrincipalMissing,
    PrincipalExpired,
    DeviceNotEnrolled,
    CredentialsMissing,
    HostUnverified,
    InsecureApiBase,
    PermissionRefused,
    ProviderMissing,
    CredentialInvalid,
    LocalModelUnavailable,
    ModelTimeout,
    ProofAdmissionRefused,
    ProofProviderFailed,
    ProofCancelled,
    ProofConnectionLost,
    ReceiptPending,
    ReceiptDelayed,
    ReceiptTerminalFailure,
    ReceiptMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryCard {
    pub title: &'static str,
    pub message: &'static str,
    pub actions: &'static [RecoveryAction],
}

impl FirstRunFailure {
    pub(crate) fn card(self) -> RecoveryCard {
        use RecoveryAction as Action;
        match self {
            Self::DockerMissing => RecoveryCard {
                title: "Docker Desktop is needed",
                message: "Company OS keeps its local services isolated with Docker Desktop. Your company data is still safe.",
                actions: &[Action::OpenDocker, Action::Retry],
            },
            Self::InstallerFailed => RecoveryCard {
                title: "Company OS could not start",
                message: "The local runtime did not start. Your existing company and agents are unchanged. Try again or copy the support details.",
                actions: &[Action::Retry, Action::ContactSupport],
            },
            Self::ApiUnavailable => RecoveryCard {
                title: "Company OS is not responding",
                message: "The local service may still be starting. Retry, or let the app restart it safely.",
                actions: &[Action::Retry, Action::RestartRuntime],
            },
            Self::DatabaseUnavailable => RecoveryCard {
                title: "Company records are temporarily unavailable",
                message: "The app cannot reach the local company database. Restarting Company OS will not erase your records.",
                actions: &[Action::RestartRuntime, Action::Retry],
            },
            Self::CompanyNameRejected => RecoveryCard {
                title: "Choose a different company name",
                message: "That name could not be accepted. Edit it and try once more.",
                actions: &[Action::EditCompanyName, Action::Retry],
            },
            Self::PrincipalMissing => RecoveryCard {
                title: "Company access needs to be activated",
                message: "Open the workspace to verify access on this device. Your existing company will be selected automatically when it is the only authorized company.",
                actions: &[Action::SignInAgain],
            },
            Self::PrincipalExpired => RecoveryCard {
                title: "Company access expired",
                message: "Open the workspace to sign in on this device. Your existing company will be verified there, without switching companies.",
                actions: &[Action::SignInAgain],
            },
            Self::DeviceNotEnrolled => RecoveryCard {
                title: "This computer is not enrolled",
                message: "Sign in to Company OS once on this computer so the desktop can renew access and run agents for your company. Until then it cannot connect.",
                actions: &[Action::SignInAgain, Action::Retry],
            },
            Self::CredentialsMissing => RecoveryCard {
                title: "Company OS sign-in files are missing",
                message: "The desktop could not read the local Company OS credentials; the details below name the file and where it was expected. Restarting Company OS from the desktop recreates them in the right place.",
                actions: &[Action::RestartRuntime, Action::SignInAgain],
            },
            Self::HostUnverified => RecoveryCard {
                title: "Company OS could not prove it is your company",
                message: "The service at the configured address did not prove it holds your company's signing key, so no credentials were sent. The details below say what it answered. Restart Company OS from the desktop, or check that the address points at your company.",
                actions: &[Action::RestartRuntime, Action::Retry],
            },
            Self::InsecureApiBase => RecoveryCard {
                title: "The Company OS address is not secure",
                message: "The configured Company OS address uses plain HTTP to another computer, so the desktop will not send credentials to it. Use an HTTPS address, or run Company OS on this computer.",
                actions: &[Action::Retry],
            },
            Self::PermissionRefused => RecoveryCard {
                title: "Company access was rejected",
                message: "The saved company credential was rejected. Your company and agents are unchanged. Open the workspace to sign in or request access on this device, then retry.",
                actions: &[Action::RequestAccess, Action::Retry],
            },
            Self::ProviderMissing => RecoveryCard {
                title: "Connect a model to continue",
                message: "Choose a cloud provider or a local model, then test the connection.",
                actions: &[Action::ConnectProvider, Action::ChooseModel],
            },
            Self::CredentialInvalid => RecoveryCard {
                title: "The model connection was refused",
                message: "Update the provider connection, then test it again. The saved credential is never shown here.",
                actions: &[Action::ConnectProvider, Action::RetryModelTest],
            },
            Self::LocalModelUnavailable => RecoveryCard {
                title: "The local model is unavailable",
                message: "Start the local model service or choose another model for this proof.",
                actions: &[Action::ChooseModel, Action::RetryModelTest],
            },
            Self::ModelTimeout => RecoveryCard {
                title: "The model test took too long",
                message: "The provider may be busy. Retry the test or choose another model.",
                actions: &[Action::RetryModelTest, Action::ChooseModel],
            },
            Self::ProofAdmissionRefused => RecoveryCard {
                title: "The proof task needs your review",
                message: "Company policy did not admit this task. Review the reason before trying again.",
                actions: &[Action::ReviewReason, Action::RetryProof],
            },
            Self::ProofProviderFailed => RecoveryCard {
                title: "The provider could not finish the proof",
                message: "The task record is preserved. Retry it safely or choose another model.",
                actions: &[Action::RetryProof, Action::ChooseModel],
            },
            Self::ProofCancelled => RecoveryCard {
                title: "The proof task was cancelled",
                message: "No completion was claimed. You can retry the same bounded task.",
                actions: &[Action::RetryProof, Action::OpenActivity],
            },
            Self::ProofConnectionLost => RecoveryCard {
                title: "The proof lost its connection",
                message: "The durable task record is still available. Reconnect before retrying.",
                actions: &[Action::Reconnect, Action::RetryProof],
            },
            Self::ReceiptPending => RecoveryCard {
                title: "The proof is still running",
                message: "Company OS has not issued a final receipt yet.",
                actions: &[Action::ContinueWaiting, Action::OpenActivity],
            },
            Self::ReceiptDelayed => RecoveryCard {
                title: "The receipt is taking longer than expected",
                message: "Refresh the receipt while Company OS finishes projecting the durable result.",
                actions: &[Action::RefreshReceipt, Action::ContinueWaiting],
            },
            Self::ReceiptTerminalFailure => RecoveryCard {
                title: "The proof ended without a successful receipt",
                message: "Open activity to review the recorded outcome, then retry with the same company context.",
                actions: &[Action::OpenActivity, Action::RetryProof],
            },
            Self::ReceiptMissing => RecoveryCard {
                title: "Company OS could not verify the receipt",
                message: "Refresh once more. If it remains missing, copy the safe support details from this screen.",
                actions: &[Action::RefreshReceipt, Action::ContactSupport],
            },
        }
    }
}

pub(crate) fn failure_from_issue_code(code: &str) -> FirstRunFailure {
    match code {
        "docker_missing" => FirstRunFailure::DockerMissing,
        "installer_failed" => FirstRunFailure::InstallerFailed,
        "database_unavailable" => FirstRunFailure::DatabaseUnavailable,
        "company_name_rejected" => FirstRunFailure::CompanyNameRejected,
        "company_required" | "principal_required" => FirstRunFailure::PrincipalMissing,
        "principal_expired" => FirstRunFailure::PrincipalExpired,
        "access_refused" => FirstRunFailure::PermissionRefused,
        "device_not_enrolled" => FirstRunFailure::DeviceNotEnrolled,
        "credentials_missing" => FirstRunFailure::CredentialsMissing,
        "host_unverified" => FirstRunFailure::HostUnverified,
        "insecure_api_base" => FirstRunFailure::InsecureApiBase,
        "provider_missing" | "model_not_ready" => FirstRunFailure::ProviderMissing,
        "credential_invalid" => FirstRunFailure::CredentialInvalid,
        "local_model_unavailable" => FirstRunFailure::LocalModelUnavailable,
        "model_timeout" => FirstRunFailure::ModelTimeout,
        "proof_admission_refused" => FirstRunFailure::ProofAdmissionRefused,
        "proof_provider_failed" => FirstRunFailure::ProofProviderFailed,
        "proof_cancelled" => FirstRunFailure::ProofCancelled,
        "proof_connection_lost" => FirstRunFailure::ProofConnectionLost,
        "proof_not_ready" => FirstRunFailure::ReceiptPending,
        "receipt_delayed" => FirstRunFailure::ReceiptDelayed,
        "receipt_terminal_failure" => FirstRunFailure::ReceiptTerminalFailure,
        "receipt_missing" | "response_invalid" => FirstRunFailure::ReceiptMissing,
        _ => FirstRunFailure::ApiUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_FAILURES: &[FirstRunFailure] = &[
        FirstRunFailure::DockerMissing,
        FirstRunFailure::InstallerFailed,
        FirstRunFailure::ApiUnavailable,
        FirstRunFailure::DatabaseUnavailable,
        FirstRunFailure::CompanyNameRejected,
        FirstRunFailure::PrincipalMissing,
        FirstRunFailure::PrincipalExpired,
        FirstRunFailure::DeviceNotEnrolled,
        FirstRunFailure::CredentialsMissing,
        FirstRunFailure::HostUnverified,
        FirstRunFailure::InsecureApiBase,
        FirstRunFailure::PermissionRefused,
        FirstRunFailure::ProviderMissing,
        FirstRunFailure::CredentialInvalid,
        FirstRunFailure::LocalModelUnavailable,
        FirstRunFailure::ModelTimeout,
        FirstRunFailure::ProofAdmissionRefused,
        FirstRunFailure::ProofProviderFailed,
        FirstRunFailure::ProofCancelled,
        FirstRunFailure::ProofConnectionLost,
        FirstRunFailure::ReceiptPending,
        FirstRunFailure::ReceiptDelayed,
        FirstRunFailure::ReceiptTerminalFailure,
        FirstRunFailure::ReceiptMissing,
    ];

    #[test]
    fn every_first_run_failure_has_plain_language_recovery() {
        for failure in ALL_FAILURES {
            let card = failure.card();
            assert!(
                !card.title.trim().is_empty(),
                "missing title for {failure:?}"
            );
            assert!(
                !card.message.trim().is_empty(),
                "missing message for {failure:?}"
            );
            assert!(!card.actions.is_empty(), "missing action for {failure:?}");
            let copy = format!(
                "{} {} {}",
                card.title,
                card.message,
                card.actions
                    .iter()
                    .map(|action| action.label())
                    .collect::<Vec<_>>()
                    .join(" ")
            )
            .to_ascii_lowercase();
            for forbidden in ["`", "open terminal", "bash ", ".sh", "~/", "/users/"] {
                assert!(
                    !copy.contains(forbidden),
                    "{failure:?} contains forbidden recovery copy {forbidden:?}"
                );
            }
        }
    }
}
