use super::*;

pub(super) const SIGN_IN_NOT_ENABLED: &str =
    "Company OS sign-in is not enabled on this installation.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectorReadiness {
    Available,
    SetupSaved,
    Connected,
    Attention,
}

impl ConnectorReadiness {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::SetupSaved => "Setup saved",
            Self::Connected => "Connected",
            Self::Attention => "Needs attention",
        }
    }

    pub(super) fn explanation(self) -> &'static str {
        match self {
            Self::Available => "No connection is reported yet.",
            Self::SetupSaved => {
                "Setup is recorded. A successful connection check has not been reported."
            }
            Self::Connected => {
                "A successful connection is recorded. Individual actions still depend on permissions."
            }
            Self::Attention => {
                "A saved connection needs review. Check its status or reconnect to continue."
            }
        }
    }
}

/// A provider can have several connectors. An explicit key always wins over
/// the legacy provider fallback, so one account cannot light up every sibling.
pub(super) fn account_matches_connector(
    account: &CompanyConnectorAccountProjection,
    connector: &CompanyConnectorProjection,
) -> bool {
    match account
        .connector_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        Some(key) => {
            key.eq_ignore_ascii_case(&connector.key)
                && account
                    .provider
                    .eq_ignore_ascii_case(&connector.provider_key)
        }
        None => {
            !connector.provider_key.is_empty()
                && account
                    .provider
                    .eq_ignore_ascii_case(&connector.provider_key)
        }
    }
}

fn timestamp(value: Option<&str>) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value?).ok()
}

pub(super) fn account_failure_is_current(account: &CompanyConnectorAccountProjection) -> bool {
    match (
        account.last_failure_at.as_deref(),
        timestamp(account.last_success_at.as_deref()),
    ) {
        (None, _) => false,
        (Some(failure), Some(success)) => {
            timestamp(Some(failure)).is_none_or(|failure| failure >= success)
        }
        (Some(_), None) => true,
    }
}

pub(super) fn account_has_checked_connection(account: &CompanyConnectorAccountProjection) -> bool {
    !connector_account_needs_attention(account)
        && account.has_auth_state
        && matches!(
            account.status.trim().to_ascii_lowercase().as_str(),
            "active" | "connected" | "healthy"
        )
        && timestamp(account.last_success_at.as_deref()).is_some()
}

pub(super) fn registry_text<'a>(entry: &'a serde_json::Value, key: &str) -> &'a str {
    entry
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

pub(super) fn registry_is_custom(entry: &serde_json::Value) -> bool {
    entry.get("builtin").and_then(serde_json::Value::as_bool) == Some(false)
}

/// Account connectors still use the canonical catalog and RPCs. A runtime
/// containing "mcp" does not make a first-party OAuth account a custom server.
pub(super) fn connector_is_account(
    connector: &CompanyConnectorProjection,
    registry: Option<&serde_json::Value>,
) -> bool {
    let supported_identity = match (connector.key.as_str(), connector.provider_key.as_str()) {
        ("microsoft_365_mail", "microsoft_graph") | ("gmail_business", "gmail") => true,
        (key, provider) if key == provider => matches!(
            key,
            "google_drive"
                | "google_calendar"
                | "google_sheets"
                | "google_docs"
                | "google_slides"
                | "google_ads"
                | "google_analytics"
                | "youtube"
                | "github"
                | "slack"
                | "notion"
                | "stripe"
        ),
        _ => false,
    };
    // A failed registry read must not turn an arbitrary OAuth community
    // package into a first-party account or native read-only capability.
    supported_identity
        && connector_uses_oauth(connector)
        && !registry.is_some_and(registry_is_custom)
}

pub(super) fn connector_name(connector: &CompanyConnectorProjection) -> &str {
    match connector.key.as_str() {
        "microsoft_365_mail" => "Outlook",
        "gmail_business" | "gmail" => "Gmail",
        "google_drive" => "Google Drive",
        "google_calendar" => "Google Calendar",
        "google_sheets" => "Google Sheets",
        "google_docs" => "Google Docs",
        "google_slides" => "Google Slides",
        "google_ads" => "Google Ads",
        "google_analytics" => "Google Analytics",
        "youtube" => "YouTube",
        "github" => "GitHub",
        "slack" => "Slack",
        "notion" => "Notion",
        "stripe" => "Stripe",
        _ => &connector.label,
    }
}

pub(super) fn connector_provider_name(connector: &CompanyConnectorProjection) -> &str {
    match connector.provider_key.as_str() {
        "microsoft" | "microsoft_graph" => "Microsoft",
        "google" | "gmail" | "google_drive" | "google_calendar" | "google_sheets"
        | "google_docs" | "google_slides" | "google_ads" | "google_analytics" | "youtube" => {
            "Google"
        }
        _ => connector_name(connector),
    }
}

pub(super) fn account_identity(account: &CompanyConnectorAccountProjection) -> &str {
    account
        .account_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .or_else(|| {
            // The canonical OAuth account_ref contains a provider subject, not
            // an email address. Never expose that storage identity as the user.
            let reference = account.account_ref.trim();
            (!reference.contains([':', '/', ' ']) && reference.contains('@')).then_some(reference)
        })
        .unwrap_or("Saved account")
}

pub(super) fn account_sign_in_label(account: &CompanyConnectorAccountProjection) -> &'static str {
    if connector_account_needs_attention(account) {
        "Needs attention"
    } else if account_has_checked_connection(account) {
        "Connected"
    } else if account.has_auth_state {
        "Sign-in saved · access not checked"
    } else {
        "Sign-in needed"
    }
}

/// The saved receipt and the account projection describe different facts:
/// finishing OAuth alone cannot establish a checked connection.
pub(super) fn saved_sign_in_presentation(
    readiness: ConnectorReadiness,
    access_verified: bool,
    message: &str,
) -> (ConnectorReadiness, &'static str, String) {
    match readiness {
        ConnectorReadiness::Connected => (
            readiness,
            "Connected",
            // The projection can contain a newer access check than the saved
            // receipt. Do not repeat an obsolete "not tested" completion.
            if access_verified && !message.is_empty() {
                message.to_owned()
            } else {
                "Your sign-in is saved in Company OS. Service access is verified.".into()
            },
        ),
        ConnectorReadiness::Attention => {
            (readiness, readiness.label(), readiness.explanation().into())
        }
        _ => (
            ConnectorReadiness::SetupSaved,
            "Sign-in saved",
            if !message.is_empty() {
                message.to_owned()
            } else if access_verified {
                "Your sign-in is saved. Service access was verified. Refreshing account details…"
                    .into()
            } else {
                "Your sign-in is saved. Service access has not been verified.".into()
            },
        ),
    }
}

pub(super) fn connector_permission_label(scope: &str) -> &str {
    match scope {
        "read:user" => "Read GitHub account profile",
        "channels:read" => "View public Slack channels",
        "channels:history" => "Read messages in public Slack channels",
        "read_only" => "Read account data",
        "openid" | "profile" | "User.Read" => "Read account identity",
        "email" => "Read account email address",
        "offline_access" => "Keep account access between sessions",
        "Mail.Read" | "https://www.googleapis.com/auth/gmail.readonly" => "Read email",
        "Mail.ReadWrite" | "https://www.googleapis.com/auth/gmail.modify" => {
            "Read and manage email"
        }
        "Mail.Send" | "https://www.googleapis.com/auth/gmail.send" => "Send email",
        "https://www.googleapis.com/auth/drive.readonly" => "Read Drive files",
        "https://www.googleapis.com/auth/calendar.events" => "Read and manage calendar events",
        "https://www.googleapis.com/auth/calendar.readonly" => "Read calendars",
        "https://www.googleapis.com/auth/spreadsheets" => "Read and edit spreadsheets",
        "https://www.googleapis.com/auth/spreadsheets.readonly" => "Read spreadsheets",
        "https://www.googleapis.com/auth/documents" => "Read and edit documents",
        "https://www.googleapis.com/auth/documents.readonly" => "Read documents",
        "https://www.googleapis.com/auth/presentations" => "Read and edit presentations",
        "https://www.googleapis.com/auth/presentations.readonly" => "Read presentations",
        "https://www.googleapis.com/auth/adwords" => "Access Google Ads",
        "https://www.googleapis.com/auth/analytics.readonly" => "Read Analytics reports",
        "https://www.googleapis.com/auth/youtube.readonly" => "Read YouTube account information",
        _ => scope,
    }
}

pub(super) fn connector_readiness(
    connector: &CompanyConnectorProjection,
    accounts: &[CompanyConnectorAccountProjection],
    registry: Option<&serde_json::Value>,
) -> ConnectorReadiness {
    let linked: Vec<_> = accounts
        .iter()
        .filter(|account| account_matches_connector(account, connector))
        .collect();
    let custom = registry.filter(|entry| registry_is_custom(entry));
    if linked
        .iter()
        .any(|account| connector_account_needs_attention(account))
        || custom.is_some_and(|entry| {
            !registry_text(entry, "last_connection_error").is_empty()
                || matches!(
                    registry_text(entry, "connection_state"),
                    "failed" | "expired" | "error"
                )
                || matches!(registry_text(entry, "status"), "disabled" | "revoked")
        })
    {
        return ConnectorReadiness::Attention;
    }
    // Registry entries require an explicit, dated connection result as well
    // as trust. Counts, saved credentials and successful auth alone are setup.
    if custom.is_some_and(|entry| {
        registry_text(entry, "trust_state") == "trusted"
            && registry_text(entry, "connection_state") == "connected"
            && timestamp(Some(registry_text(entry, "connected_at"))).is_some()
    }) || (custom.is_none()
        && linked
            .iter()
            .any(|account| account_has_checked_connection(account)))
    {
        return ConnectorReadiness::Connected;
    }
    if custom.is_some()
        || !linked.is_empty()
        || connector.linked_accounts > 0
        || connector.configured_connectors > 0
    {
        ConnectorReadiness::SetupSaved
    } else {
        ConnectorReadiness::Available
    }
}

pub(super) fn connector_description(connector: &CompanyConnectorProjection) -> String {
    match connector.key.as_str() {
        "microsoft_365_mail" => "Connect your Outlook or Microsoft 365 email account.".into(),
        "gmail_business" | "gmail" => {
            "Connect your Gmail or Google Workspace email account.".into()
        }
        "google_drive" => "Bring files from Google Drive into your company's work.".into(),
        "google_calendar" => "Connect your Google Calendar for meetings and events.".into(),
        "google_sheets" => "Read your Google Sheets spreadsheets.".into(),
        "google_docs" => "Read your Google Docs documents.".into(),
        "google_slides" => "Read your Google Slides presentations.".into(),
        "google_analytics" => "Look up your Google Analytics accounts and properties.".into(),
        "youtube" => "Connect your YouTube account and channel information.".into(),
        "github" => "Connect your GitHub account.".into(),
        "slack" => "Connect your Slack workspace.".into(),
        "notion" => "Connect your Notion workspace.".into(),
        "stripe" => "Connect your Stripe account.".into(),
        "google_ads" => "Connect your Google Ads account.".into(),
        "openapi" => "Set up a custom business service with an API definition.".into(),
        "baselayer_browser" => "Set up a browser service for approved web tasks.".into(),
        _ => connector.notes.chars().take(180).collect(),
    }
}

/// Render only our own guidance. Remote errors may contain URLs, credential
/// references or provider response bodies and must never be echoed into UI.
pub(super) fn connector_error_message(error: &str) -> &'static str {
    let error = error.to_ascii_lowercase();
    if error.contains("executor_browser_setup_unavailable")
        || error.contains("setup_required")
        || error.contains("oauth_client")
        || error.contains("hsm_oauth_")
    {
        SIGN_IN_NOT_ENABLED
    } else if error.contains("403") || error.contains("forbidden") || error.contains("scope_denied")
    {
        "Your role cannot make this change. Ask a company administrator to review connector access."
    } else if error.contains("401") || error.contains("unauthorized") {
        "Company access needs a new sign-in. Reconnect the desktop to Company OS, then retry."
    } else if error.contains("untrusted")
        || error.contains("source changed")
        || error.contains("digest")
    {
        "The server source needs review. Refresh, then review the current source in Advanced."
    } else if error.contains("credential") || error.contains("reconsent") || error.contains("oauth")
    {
        "Sign-in needs attention. Reconnect the account to review provider access."
    } else if error.contains("timeout") || error.contains("timed out") {
        "The service did not respond in time. Try again when it is available."
    } else {
        "Company OS could not finish this request. Check that the service is running, refresh, and try again."
    }
}

pub(super) fn valid_credential_reference(reference: &str) -> bool {
    let mut bytes = reference.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn checked_time(value: &str) -> String {
    timestamp(Some(value))
        .map(|time| {
            time.with_timezone(&Local)
                .format("%b %-d, %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Time not available".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(key: &str) -> CompanyConnectorProjection {
        serde_json::from_value(serde_json::json!({
            "key": key, "label": key, "providerKey": key,
            "category": "business", "authMode": "oauth2",
            "nativeRuntime": "native", "notes": ""
        }))
        .unwrap()
    }

    fn account(key: &str) -> CompanyConnectorAccountProjection {
        serde_json::from_value(serde_json::json!({
            "accountId": "account-1", "provider": key, "connectorKey": key,
            "accountRef": "oauth:provider-subject", "accountLabel": "My team",
            "status": "active", "hasAuthState": true
        }))
        .unwrap()
    }

    #[test]
    fn native_business_oauth_services_are_accounts_without_executor_setup() {
        for key in ["github", "slack", "notion", "stripe"] {
            let service = service(key);
            for registry in [None, Some(serde_json::json!({"builtin": true}))] {
                assert!(
                    connector_is_account(&service, registry.as_ref()),
                    "{key} must appear in Accounts even before the registry read completes"
                );
            }
        }
    }

    #[test]
    fn custom_or_mismatched_oauth_services_stay_in_advanced() {
        for key in ["github", "slack", "notion", "stripe"] {
            let mut service = service(key);
            assert!(!connector_is_account(
                &service,
                Some(&serde_json::json!({"builtin": false}))
            ));
            service.provider_key = "community".into();
            assert!(!connector_is_account(&service, None));
            service.provider_key = key.into();
            service.auth_mode = "api_key".into();
            assert!(!connector_is_account(&service, None));
        }
        assert!(!connector_is_account(&service("community_oauth"), None));
    }

    #[test]
    fn business_account_copy_names_the_identity_being_connected() {
        for (key, name, identity) in [
            ("github", "GitHub", "GitHub account"),
            ("slack", "Slack", "Slack workspace"),
            ("notion", "Notion", "Notion workspace"),
            ("stripe", "Stripe", "Stripe account"),
        ] {
            let service = service(key);
            assert_eq!(
                connector_description(&service),
                format!("Connect your {identity}.")
            );
            assert_eq!(connector_name(&service), name);
            assert_eq!(connector_provider_name(&service), name);
        }
    }

    #[test]
    fn business_permissions_explain_the_provider_grants() {
        for (scope, label) in [
            ("read:user", "Read GitHub account profile"),
            ("channels:read", "View public Slack channels"),
            ("channels:history", "Read messages in public Slack channels"),
            ("read_only", "Read account data"),
        ] {
            assert_eq!(connector_permission_label(scope), label, "scope {scope}");
        }
        assert_eq!(connector_permission_label("future:scope"), "future:scope");
    }

    #[test]
    fn saved_verified_access_agrees_with_the_checked_account() {
        let service = service("slack");
        let mut account = account("slack");
        account.last_success_at = Some("2026-09-07T12:00:00Z".into());
        let readiness = connector_readiness(&service, &[account.clone()], None);
        let message = "Your Slack sign-in is saved. Service access was verified.";
        let (tone, label, notice) = saved_sign_in_presentation(readiness, true, message);
        assert_eq!(label, account_sign_in_label(&account));
        assert_eq!(tone, ConnectorReadiness::Connected);
        assert_eq!(notice, message);
    }

    #[test]
    fn saved_unverified_access_keeps_the_host_completion_message() {
        let service = service("notion");
        let account = account("notion");
        let readiness = connector_readiness(&service, &[account.clone()], None);
        let message = "Your Notion sign-in is saved. Service access has not been tested yet.";
        let (tone, label, notice) = saved_sign_in_presentation(readiness, false, message);
        assert_eq!(tone, ConnectorReadiness::SetupSaved);
        assert_eq!(label, "Sign-in saved");
        assert_eq!(notice, message);
        assert_eq!(
            account_sign_in_label(&account),
            "Sign-in saved · access not checked"
        );
    }

    #[test]
    fn a_later_success_replaces_the_unverified_completion_notice() {
        let service = service("stripe");
        let mut account = account("stripe");
        account.last_success_at = Some("2026-09-07T12:00:00Z".into());
        let (tone, label, notice) = saved_sign_in_presentation(
            connector_readiness(&service, &[account], None),
            false,
            "Sign-in saved. Service access has not been tested yet.",
        );
        assert_eq!(tone, ConnectorReadiness::Connected);
        assert_eq!(label, "Connected");
        assert_eq!(
            notice,
            "Your sign-in is saved in Company OS. Service access is verified."
        );
    }

    #[test]
    fn a_saved_receipt_cannot_override_a_current_account_failure() {
        let service = service("github");
        let mut account = account("github");
        account.last_success_at = Some("2026-09-07T12:00:00Z".into());
        account.last_failure_at = Some("2026-09-07T12:01:00Z".into());
        let (tone, label, notice) = saved_sign_in_presentation(
            connector_readiness(&service, &[account], None),
            true,
            "Service access was verified.",
        );
        assert_eq!(tone, ConnectorReadiness::Attention);
        assert_eq!(label, "Needs attention");
        assert_eq!(notice, ConnectorReadiness::Attention.explanation());
    }

    #[test]
    fn a_verified_receipt_keeps_saved_status_until_matching_accounts_arrive() {
        let service = service("slack");
        let mut other = account("notion");
        other.last_success_at = Some("2026-09-07T12:00:00Z".into());
        let (tone, label, notice) = saved_sign_in_presentation(
            connector_readiness(&service, &[other], None),
            true,
            "Your sign-in is saved. Service access was verified.",
        );
        assert_eq!(tone, ConnectorReadiness::SetupSaved);
        assert_eq!(label, "Sign-in saved");
        assert_eq!(
            notice,
            "Your sign-in is saved. Service access was verified."
        );
    }
}
