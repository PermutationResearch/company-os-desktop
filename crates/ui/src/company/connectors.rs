use super::*;

mod readiness;
mod sources;
use readiness::*;
use zeron_rpc::RpcError;

fn transient_catalog_error(error: &RpcError) -> bool {
    match error {
        RpcError::Transport(_) | RpcError::Closed => true,
        RpcError::Failed(message) => {
            message.starts_with("error sending request")
                || message.starts_with("Company OS returned HTTP 5")
                || message.contains("timed out")
                || message.contains("connection is unavailable")
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectorFilter {
    All,
    Connected,
    SetupSaved,
    Available,
    Attention,
}

impl ConnectorFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Connected => "Connected",
            Self::SetupSaved => "Setup saved",
            Self::Available => "Available",
            Self::Attention => "Needs attention",
        }
    }

    fn matches(self, readiness: ConnectorReadiness) -> bool {
        match self {
            Self::All => true,
            Self::Connected => readiness == ConnectorReadiness::Connected,
            Self::SetupSaved => readiness == ConnectorReadiness::SetupSaved,
            Self::Available => readiness == ConnectorReadiness::Available,
            Self::Attention => readiness == ConnectorReadiness::Attention,
        }
    }
}

pub(super) fn selected_service_after_refresh(
    selected: Option<&str>,
    visible: &[CompanyConnectorProjection],
    loading: bool,
) -> Option<String> {
    // Search edits and registry replies can arrive before the refreshed
    // catalog. Preserve the new service's identity until that read completes.
    if loading
        || visible
            .iter()
            .any(|connector| Some(connector.key.as_str()) == selected)
    {
        selected.map(str::to_owned)
    } else {
        visible.first().map(|connector| connector.key.clone())
    }
}

pub(super) fn connector_account_needs_attention(
    account: &CompanyConnectorAccountProjection,
) -> bool {
    account
        .last_error
        .as_deref()
        .is_some_and(|error| !error.trim().is_empty())
        || matches!(
            account.status.trim().to_ascii_lowercase().as_str(),
            "failed"
                | "error"
                | "expired"
                | "revoked"
                | "disabled"
                | "disconnected"
                | "inactive"
                | "needs_reconsent"
        )
        || account_failure_is_current(account)
        || account
            .token_refresh_status
            .as_deref()
            .is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "needs_reconsent" | "failed" | "expired" | "revoked"
                )
            })
}

/// True when the directory holds nothing to show.
pub(super) fn directory_entries_empty(entries: &[serde_json::Value]) -> bool {
    entries.is_empty()
}

pub(super) fn connector_matches_query(connector: &CompanyConnectorProjection, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    query.is_empty()
        || [
            connector_name(connector),
            connector_provider_name(connector),
            connector.label.as_str(),
            connector.key.as_str(),
            connector.provider_key.as_str(),
            connector.category.as_str(),
            connector.notes.as_str(),
            connector.native_runtime.as_str(),
        ]
        .iter()
        .any(|value| value.to_ascii_lowercase().contains(&query))
}

#[cfg(test)]
pub(super) fn connector_formats(connector: &CompanyConnectorProjection) -> Vec<&'static str> {
    let runtime = connector.native_runtime.to_ascii_lowercase();
    let mut formats = Vec::new();
    if runtime.contains("mcp") {
        formats.push("MCP");
    }
    if runtime.contains("http") || runtime.contains("api") {
        formats.push("API");
    }
    if runtime.contains("native") {
        formats.push("NATIVE");
    }
    if formats.is_empty() {
        formats.push("TOOL");
    }
    formats
}

/// Resolve a provider mark from the public connector identity only. Connector
/// keys are intentionally the primary match because they stay stable even
/// when a catalog label is localized or renamed.
pub(crate) fn connector_brand_icon(connector: &CompanyConnectorProjection) -> &'static str {
    let key = connector.key.to_ascii_lowercase();
    let provider = connector.provider_key.to_ascii_lowercase();
    let identity = format!("{key} {provider}");
    if identity.contains("github") {
        crate::icons::GITHUB_MARK
    } else if identity.contains("slack") {
        crate::icons::SLACK_MARK
    } else if identity.contains("notion") {
        crate::icons::NOTION_MARK
    } else if identity.contains("gmail") || identity.contains("google_mail") {
        crate::icons::GMAIL_MARK
    } else if key == "microsoft_365_mail" {
        crate::icons::OUTLOOK_MARK
    } else if identity.contains("google_ads") || identity.contains("googleads") {
        crate::icons::GOOGLE_ADS_MARK
    } else if identity.contains("stripe") {
        crate::icons::STRIPE_MARK
    } else if identity.contains("openapi") {
        crate::icons::OPENAPI_MARK
    } else if identity.contains("baselayer") {
        crate::icons::BASELAYER_MARK
    } else {
        crate::icons::CONNECTOR_MARK
    }
}

// Retained only for the legacy URL behavior test in company.rs. Native
// connector actions never route to Company Console.
#[cfg(test)]
pub(super) fn company_console_connection_url_for_base(base: &str, connector_key: &str) -> String {
    format!(
        "{}/workspace/credentials?tab=integrations&connector={}",
        base.trim_end_matches('/'),
        url_query_component(connector_key)
    )
}

#[cfg(test)]
pub(super) fn url_query_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(char::from(b"0123456789ABCDEF"[(byte >> 4) as usize]));
            encoded.push(char::from(b"0123456789ABCDEF"[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExecutorConnectorSpec {
    /// The integration slug used by Executor's browser route.
    pub(super) integration_slug: String,
    /// The namespace emitted by Executor's MCP tools and used for sync.
    pub(super) tool_namespace: String,
}

pub(super) fn connector_uses_oauth(connector: &CompanyConnectorProjection) -> bool {
    matches!(
        connector.auth_mode.trim().to_ascii_lowercase().as_str(),
        "oauth" | "oauth2" | "oauth_2" | "authorization_code"
    )
}

/// Use Company OS's explicit Executor namespace as the only desktop routing
/// fact for importing legacy sign-ins in Connection details. Primary Connect
/// uses the native sign-in RPC and leaves provider routing to the host.
pub(super) fn executor_connector_spec(
    connector: &CompanyConnectorProjection,
) -> Option<ExecutorConnectorSpec> {
    if !connector_uses_oauth(connector)
        || !connector
            .native_runtime
            .to_ascii_lowercase()
            .contains("executor")
    {
        return None;
    }
    let namespace = connector
        .executor_namespace
        .as_deref()
        .map(str::trim)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })?;
    Some(ExecutorConnectorSpec {
        integration_slug: namespace.to_owned(),
        tool_namespace: namespace.to_owned(),
    })
}

fn executor_imported_accounts(value: &serde_json::Value) -> bool {
    value
        .pointer("/sync/accountsUpserted")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|accounts| {
            accounts
                .iter()
                .any(|account| account.as_str().is_some_and(|account| !account.is_empty()))
        })
}

fn executor_sync_notice(label: &str, value: &serde_json::Value) -> String {
    if executor_imported_accounts(value) {
        format!("{label} setup was refreshed. Account details were imported.")
    } else {
        format!(
            "No account details were imported for {label}. Choose Connect to sign in with the provider."
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectorSignInStatus {
    Starting,
    Waiting,
    Saving,
    Saved,
    Cancelled,
    Expired,
    Error,
    SetupRequired,
    Unsupported,
}

impl ConnectorSignInStatus {
    fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Waiting | Self::Saving)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Starting => "Opening sign-in…",
            Self::Waiting => "Waiting for sign-in",
            Self::Saving => "Saving sign-in…",
            Self::Saved => "Sign-in saved",
            Self::Cancelled => "Sign-in cancelled",
            Self::Expired => "Sign-in expired",
            Self::Error => "Sign-in could not finish",
            Self::SetupRequired => "Sign-in unavailable",
            Self::Unsupported => "Sign-in unavailable",
        }
    }
}

struct ConnectorSignIn {
    connector: CompanyConnectorProjection,
    // OAuth's provider (for example "google") is distinct from the catalog's
    // service provider key (for example "gmail"). Retain both from their source.
    provider: Option<String>,
    status: ConnectorSignInStatus,
    session_id: Option<String>,
    authorization_url: Option<String>,
    expires_at: Option<String>,
    message: String,
    access_verified: bool,
    setup_env: Vec<String>,
    setup_url: Option<String>,
    setup_details_open: bool,
    cancelling: bool,
}

impl ConnectorSignIn {
    fn new(connector: CompanyConnectorProjection) -> Self {
        Self {
            connector,
            provider: None,
            status: ConnectorSignInStatus::Starting,
            session_id: None,
            authorization_url: None,
            expires_at: None,
            message: "Preparing provider sign-in…".into(),
            access_verified: false,
            setup_env: Vec::new(),
            setup_url: None,
            setup_details_open: false,
            cancelling: false,
        }
    }

    fn matches(&self, connector: &CompanyConnectorProjection) -> bool {
        self.connector.key == connector.key && self.connector.provider_key == connector.provider_key
    }
}

/// The host validates the provider's authorization origin. Also reject local,
/// non-HTTPS and ambiguous URLs at the desktop's platform-opening boundary.
fn connector_https_url(raw: &str) -> Option<String> {
    if raw.contains(|ch: char| ch.is_control() || ch.is_whitespace() || ch == '\\') {
        return None;
    }
    let url = gpui::http_client::Url::parse(raw).ok()?;
    let gpui::http_client::Host::Domain(host) = url.host()? else {
        return None;
    };
    let host = host.trim_end_matches('.');
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && host.contains('.')
        && !host.ends_with(".localhost")
        && !host.ends_with(".local"))
    .then(|| url.to_string())
}

fn sign_in_message(value: &serde_json::Value, fallback: &str) -> String {
    // These are public messages from the sign-in RPC, never raw RPC errors or
    // provider response bodies. Keep the inline status bounded and readable.
    value
        .get("message")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .unwrap_or(fallback)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(600)
        .collect()
}

#[derive(Clone, Copy)]
struct ConnectorPalette {
    surface: gpui::Hsla,
    wash: gpui::Hsla,
    hover: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    solid: gpui::Hsla,
    on_solid: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
}

impl ConnectorPalette {
    fn new(cx: &gpui::App) -> Self {
        let theme = Theme::of(cx);
        Self {
            surface: theme.bg,
            wash: theme.element_active,
            hover: theme.element_hover,
            ink: theme.text,
            muted: theme.text_muted,
            border: theme.border,
            solid: theme.solid,
            on_solid: theme.on_solid,
            green: theme.success,
            amber: theme.warning,
            red: theme.danger,
        }
    }

    fn status_color(self, readiness: ConnectorReadiness) -> gpui::Hsla {
        match readiness {
            ConnectorReadiness::Connected => self.green,
            ConnectorReadiness::Attention => self.red,
            ConnectorReadiness::SetupSaved => self.amber,
            ConnectorReadiness::Available => self.muted,
        }
    }
}

/// Native accounts, with custom infrastructure in a separate view. Availability,
/// saved setup and a successful connection are distinct server-owned facts.
#[derive(Clone, Copy)]
enum ConnectorTab {
    Accounts,
    Sources,
    Advanced,
}

// Return to the previous workspace without replaying a protected operation.
impl gpui::EventEmitter<()> for ConnectorsPage {}

pub struct ConnectorsPage {
    sources: sources::SourceList,
    state: Entity<AppState>,
    projection: Option<CompanyConnectorsProjection>,
    selected: Option<String>,
    filter: ConnectorFilter,
    search: Entity<ComposerInput>,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    registry_error: Option<SharedString>,
    directory_error: Option<SharedString>,
    loading: bool,
    action_loading: bool,
    sign_in: Option<ConnectorSignIn>,
    sign_in_generation: u64,
    sign_in_task: Option<Task<()>>,
    sign_in_cancel_task: Option<Task<()>>,
    sign_in_setup_key: Option<String>,
    sign_in_setup: Option<Result<serde_json::Value, ()>>,
    sign_in_setup_task: Option<Task<()>>,
    registry: Option<serde_json::Value>,
    advanced_view: bool,
    other_view_selection: Option<String>,
    show_add: bool,
    show_directory: bool,
    compact_detail: bool,
    details_for: Option<String>,
    pending_trust: Option<(String, String)>,
    review_tool: Option<(String, String)>,
    add_key: Entity<ComposerInput>,
    add_label: Entity<ComposerInput>,
    add_url: Entity<ComposerInput>,
    add_command: Entity<ComposerInput>,
    add_args: Entity<ComposerInput>,
    add_credential: Entity<ComposerInput>,
    add_protocol: Entity<ComposerInput>,
    directory_search: Entity<ComposerInput>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    registry_task: Option<Task<()>>,
    directory: Vec<serde_json::Value>,
    directory_query: String,
    directory_loading: bool,
    directory_task: Option<Task<()>>,
    _search_events: Subscription,
    _directory_events: Subscription,
}

impl ConnectorsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| ComposerInput::new("Search connectors", cx));
        let search_events = cx.subscribe(&search, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                page.ensure_selection(cx);
                cx.notify();
            }
        });
        let directory_search = cx.new(|cx| ComposerInput::new("Search community servers", cx));
        let directory_events = cx.subscribe(&directory_search, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited)
                && page.advanced_view
                && page.show_directory
            {
                page.maybe_search_directory(cx);
            }
        });
        let mut page = Self {
            sources: sources::SourceList::default(),
            state,
            projection: None,
            selected: None,
            filter: ConnectorFilter::All,
            search,
            error: None,
            notice: None,
            registry_error: None,
            directory_error: None,
            loading: false,
            action_loading: false,
            sign_in: None,
            sign_in_generation: 0,
            sign_in_task: None,
            sign_in_cancel_task: None,
            sign_in_setup_key: None,
            sign_in_setup: None,
            sign_in_setup_task: None,
            registry: None,
            advanced_view: false,
            other_view_selection: None,
            show_add: false,
            show_directory: false,
            compact_detail: false,
            details_for: None,
            pending_trust: None,
            review_tool: None,
            add_key: cx.new(|cx| ComposerInput::new("e.g. company_documents", cx)),
            add_label: cx.new(|cx| ComposerInput::new("e.g. Company documents", cx)),
            add_url: cx.new(|cx| ComposerInput::new("https://example.com/mcp", cx)),
            add_command: cx.new(|cx| ComposerInput::new("Executable only, e.g. npx", cx)),
            add_args: cx.new(|cx| ComposerInput::new("[\"-y\", \"package-name\"]", cx)),
            add_credential: cx
                .new(|cx| ComposerInput::new("Environment variable name, e.g. SERVICE_TOKEN", cx)),
            add_protocol: cx
                .new(|cx| ComposerInput::new("Optional; use the server's documented version", cx)),
            directory_search,
            load_task: None,
            action_task: None,
            registry_task: None,
            directory: Vec::new(),
            directory_query: String::new(),
            directory_loading: false,
            directory_task: None,
            _search_events: search_events,
            _directory_events: directory_events,
        };
        page.refresh(cx);
        page
    }

    fn registry_entry(&self, connector_key: &str) -> Option<&serde_json::Value> {
        let entries = self.registry.as_ref()?.get("connectors")?.as_array()?;
        // A registered company server can share a platform template's key.
        // Review that existing server rather than treating it as a new setup.
        entries
            .iter()
            .filter(|entry| registry_text(entry, "key") == connector_key)
            .max_by_key(|entry| registry_is_custom(entry))
    }

    fn readiness(&self, connector: &CompanyConnectorProjection) -> ConnectorReadiness {
        connector_readiness(
            connector,
            self.projection
                .as_ref()
                .map(|p| p.accounts.as_slice())
                .unwrap_or_default(),
            self.registry_entry(&connector.key),
        )
    }

    fn is_account(&self, connector: &CompanyConnectorProjection) -> bool {
        connector_is_account(connector, self.registry_entry(&connector.key))
    }

    fn account_status_label(&self, connector: &CompanyConnectorProjection) -> &'static str {
        match self.readiness(connector) {
            ConnectorReadiness::Connected => {
                if matches!(
                    connector.key.as_str(),
                    "microsoft_365_mail" | "gmail_business" | "gmail"
                ) {
                    "Connected email"
                } else {
                    "Connected"
                }
            }
            ConnectorReadiness::Attention => "Needs attention",
            ConnectorReadiness::SetupSaved => {
                if self.projection.as_ref().is_some_and(|projection| {
                    projection.accounts.iter().any(|account| {
                        account_matches_connector(account, connector) && account.has_auth_state
                    })
                }) {
                    "Sign-in saved"
                } else {
                    "Sign-in needed"
                }
            }
            ConnectorReadiness::Available => "Available",
        }
    }

    fn select_tab(&mut self, tab: ConnectorTab, cx: &mut Context<Self>) {
        match tab {
            ConnectorTab::Sources => {
                self.sources.visible = true;
                self.load_sources(cx);
            }
            ConnectorTab::Accounts => self.set_view(false, cx),
            ConnectorTab::Advanced => self.set_view(true, cx),
        }
    }

    fn set_view(&mut self, advanced: bool, cx: &mut Context<Self>) {
        if self.sources.visible {
            self.sources.visible = false;
            cx.notify();
        }
        if self.advanced_view == advanced {
            return;
        }
        self.advanced_view = advanced;
        std::mem::swap(&mut self.selected, &mut self.other_view_selection);
        self.filter = ConnectorFilter::All;
        self.compact_detail = false;
        self.pending_trust = None;
        self.review_tool = None;
        // Keep custom form inputs and its visibility when visiting Accounts.
        self.ensure_selection(cx);
        cx.notify();
    }

    fn visible_connectors(&self, cx: &Context<Self>) -> Vec<CompanyConnectorProjection> {
        let query = self.search.read(cx).text();
        let mut connectors: Vec<_> = self
            .projection
            .as_ref()
            .into_iter()
            .flat_map(|p| p.connectors.iter())
            .filter(|connector| self.is_account(connector) != self.advanced_view)
            .filter(|connector| {
                connector_matches_query(connector, query)
                    || self.projection.as_ref().is_some_and(|projection| {
                        projection.accounts.iter().any(|account| {
                            account_matches_connector(account, connector)
                                && account_identity(account)
                                    .to_ascii_lowercase()
                                    .contains(&query.trim().to_ascii_lowercase())
                        })
                    })
            })
            .filter(|connector| {
                let readiness = self.readiness(connector);
                if !self.advanced_view && self.filter == ConnectorFilter::Available {
                    matches!(
                        readiness,
                        ConnectorReadiness::Available | ConnectorReadiness::SetupSaved
                    )
                } else {
                    self.filter.matches(readiness)
                }
            })
            .cloned()
            .collect();
        // Only the canonical projection supplies entries. Familiar names do
        // not create unsupported connectors or accounts in the desktop.
        connectors.sort_by_cached_key(|connector| {
            (
                match self.readiness(connector) {
                    ConnectorReadiness::Attention => 0,
                    ConnectorReadiness::Connected => 1,
                    ConnectorReadiness::SetupSaved => 2,
                    ConnectorReadiness::Available => 3,
                },
                match connector.key.as_str() {
                    "microsoft_365_mail" => 0,
                    "gmail_business" | "gmail" => 1,
                    _ => 2,
                },
                connector_name(connector).to_ascii_lowercase(),
            )
        });
        connectors
    }

    fn ensure_selection(&mut self, cx: &Context<Self>) {
        let visible = self.visible_connectors(cx);
        let preserve_pending =
            self.loading && self.selected.is_some() && self.selected_connector().is_none();
        let selected =
            selected_service_after_refresh(self.selected.as_deref(), &visible, preserve_pending);
        if selected.is_none() {
            self.compact_detail = false;
        }
        if selected != self.selected {
            self.selected = selected;
            self.pending_trust = None;
            self.review_tool = None;
        }
    }

    fn selected_connector(&self) -> Option<CompanyConnectorProjection> {
        self.projection
            .as_ref()?
            .connectors
            .iter()
            .find(|connector| Some(connector.key.as_str()) == self.selected.as_deref())
            .cloned()
    }

    fn host_sign_in_spec(
        &self,
        connector: &CompanyConnectorProjection,
    ) -> Option<ExecutorConnectorSpec> {
        executor_connector_spec(connector).or_else(|| {
            // The authenticate endpoint reports external auth only when this
            // trusted custom connector has an explicit host-owned namespace.
            let entry = self.registry_entry(&connector.key)?;
            if !registry_is_custom(entry)
                || registry_text(entry, "trust_state") != "trusted"
                || registry_text(entry, "auth_state") != "external"
            {
                return None;
            }
            let mut host_connector = connector.clone();
            host_connector.auth_mode = registry_text(entry, "auth_mode").to_owned();
            host_connector.executor_namespace =
                Some(registry_text(entry, "executor_namespace").to_owned());
            host_connector.native_runtime = "executor_mcp".into();
            executor_connector_spec(&host_connector)
        })
    }

    pub(crate) fn revisit(&mut self, cx: &mut Context<Self>) {
        if self.sources.visible {
            self.load_sources(cx);
        }
        if !self.loading && !self.action_loading && !self.sign_in_active() {
            self.refresh(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.sign_in_setup_key = None;
        self.sign_in_setup_task = None;
        self.load(cx);
        self.load_registry(cx);
        if self.advanced_view && self.show_directory {
            self.search_directory(self.directory_query.clone(), cx);
        }
    }

    /// Selection reads provider readiness only. Account authorization remains
    /// behind the explicit Connect action and is rechecked by the host there.
    fn ensure_sign_in_setup(&mut self, cx: &mut Context<Self>) {
        if self.advanced_view && (self.show_directory || self.show_add) {
            return;
        }
        let selected = self.selected_connector().filter(connector_uses_oauth);
        let key = selected.as_ref().map(|connector| connector.key.clone());
        if self.sign_in_setup_key == key {
            return;
        }
        self.sign_in_setup_key = key.clone();
        self.sign_in_setup = None;
        self.sign_in_setup_task = None;
        let Some(key) = key else { return };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.sign_in_setup = Some(Err(()));
            return;
        };
        self.sign_in_setup_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::READ_COMPANY_CONNECTOR_SIGN_IN_SETUP,
                    serde_json::json!({"connectorKey": key}),
                )
                .await
                .map_err(|_| ());
            let _ = this.update(cx, |page, cx| {
                if page.sign_in_setup_key.as_deref() != Some(key.as_str()) {
                    return;
                }
                if result
                    .as_ref()
                    .is_ok_and(|value| value["status"] == "ready")
                    && page.sign_in.as_ref().is_some_and(|sign_in| {
                        sign_in.connector.key == key
                            && matches!(
                                sign_in.status,
                                ConnectorSignInStatus::SetupRequired
                                    | ConnectorSignInStatus::Unsupported
                            )
                    })
                {
                    page.sign_in = None;
                }
                page.sign_in_setup = Some(result);
                cx.notify();
            });
        }));
    }

    fn show_sign_in_setup(&mut self, connector_key: &str, cx: &mut Context<Self>) {
        if self.sign_in_active() || self.sign_in_setup_key.as_deref() != Some(connector_key) {
            return;
        }
        let Some(Ok(value)) = self.sign_in_setup.clone() else {
            return;
        };
        // This read-only action accepts setup states only. It never passes an
        // authorization URL to the platform opener, even from a bad RPC reply.
        if !matches!(
            value["status"].as_str(),
            Some("setup_required" | "unsupported")
        ) {
            return;
        }
        let Some(connector) = self.selected_connector() else {
            return;
        };
        self.sign_in = Some(ConnectorSignIn::new(connector));
        self.apply_sign_in_start(value, cx);
        if let Some(sign_in) = self.sign_in.as_mut() {
            sign_in.setup_details_open = true;
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            // The desktop engine and the API can become ready at different times.
            // Re-acquire the handle on each attempt. Never replay an account action.
            let mut delays = [250, 500, 1000, 2000, 4000, 8000, 12000, 15000].into_iter();
            loop {
                let Ok(engine) = this.update(cx, |page, cx| page.state.read(cx).engine().cloned())
                else {
                    return;
                };
                let result = match engine {
                    Some(engine) => {
                        engine
                            .client()
                            .call(methods::READ_COMPANY_CONNECTORS, serde_json::json!({}))
                            .await
                    }
                    None => Err(RpcError::Closed),
                };
                if result
                    .as_ref()
                    .is_err_and(|err| transient_catalog_error(err))
                    && let Some(ms) = delays.next()
                {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms))
                        .await;
                    continue;
                }
                let _ = this.update(cx, |page, cx| {
                    page.loading = false;
                    let projection = result
                        .map_err(|error| {
                            if transient_catalog_error(&error) {
                                "Couldn’t load accounts. Try again in a moment."
                            } else {
                                connector_error_message(&error.to_string())
                            }
                        })
                        .and_then(|value| {
                            serde_json::from_value::<CompanyConnectorsProjection>(value)
                                .map_err(|_| "Couldn’t read the connector list. Try again.")
                        });
                    match projection {
                        Ok(projection) => {
                            if page
                                .projection
                                .as_ref()
                                .is_some_and(|old| old.company_id != projection.company_id)
                            {
                                *page = Self::new(page.state.clone(), cx);
                                cx.notify();
                                return;
                            }
                            page.projection = Some(projection);
                            page.ensure_selection(cx);
                            if page.registry_task.is_none() || page.registry_error.is_some() {
                                page.load_registry(cx);
                            }
                        }
                        Err(message) => {
                            page.projection = None;
                            page.registry_task = None;
                            page.registry = None;
                            page.ensure_selection(cx);
                            page.error = Some(message.into());
                        }
                    }
                    cx.notify();
                });
                break;
            }
        }));
        cx.notify();
    }

    fn load_registry(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.registry_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::READ_COMPANY_MCP_REGISTRY, serde_json::json!({}))
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(value)
                        if value
                            .get("connectors")
                            .and_then(serde_json::Value::as_array)
                            .is_some() =>
                    {
                        page.registry = Some(value);
                        page.registry_error = None;
                        // An old digest can never confirm a newly changed source.
                        if let Some((key, digest)) = &page.pending_trust {
                            if page
                                .registry_entry(key)
                                .is_none_or(|entry| registry_text(entry, "source_digest") != digest)
                            {
                                page.pending_trust = None;
                            }
                        }
                    }
                    _ => {
                        page.registry = None;
                        page.pending_trust = None;
                        page.registry_error =
                            Some("Custom server status is unavailable. Refresh to retry.".into());
                    }
                }
                page.ensure_selection(cx);
                cx.notify();
            });
        }));
    }

    fn sign_in_active(&self) -> bool {
        self.sign_in
            .as_ref()
            .is_some_and(|sign_in| sign_in.status.active())
    }

    fn open_native_connector_setup(
        &mut self,
        connector: CompanyConnectorProjection,
        cx: &mut Context<Self>,
    ) {
        let custom = self
            .registry_entry(&connector.key)
            .is_some_and(registry_is_custom);
        if !self.visible_connectors(cx).iter().any(|service| {
            service.key == connector.key && service.provider_key == connector.provider_key
        }) {
            self.filter = ConnectorFilter::All;
            self.search.update(cx, |input, cx| input.set_text("", cx));
        }
        self.selected = Some(connector.key.clone());
        self.compact_detail = true;
        self.show_directory = false;
        if custom {
            self.advanced_view = true;
        }
        self.details_for = (!custom).then(|| connector.key.clone());
        // Built-in credentials belong to company credential setup. Inspection
        // must never copy that service's identity or auth into MCP creation.
        self.show_add = false;
        self.pending_trust = None;
        self.review_tool = None;
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    /// The selected catalog identity is the whole request. The host owns the
    /// provider registration, authorization URL and credential persistence.
    fn connector_action(&mut self, connector_key: String, cx: &mut Context<Self>) {
        if self.action_loading || self.sign_in_active() {
            return;
        }
        let Some(connector) = self
            .projection
            .as_ref()
            .and_then(|projection| {
                projection
                    .connectors
                    .iter()
                    .find(|c| c.key == connector_key)
            })
            .cloned()
        else {
            return;
        };
        if !connector_uses_oauth(&connector) {
            self.open_native_connector_setup(connector, cx);
            return;
        }
        self.sign_in_generation += 1;
        let generation = self.sign_in_generation;
        self.sign_in_cancel_task = None;
        self.error = None;
        self.notice = None;
        self.sign_in = Some(ConnectorSignIn::new(connector));
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            if let Some(sign_in) = self.sign_in.as_mut() {
                sign_in.status = ConnectorSignInStatus::Error;
                sign_in.message = "Sign-in couldn’t start. Try again in a moment.".into();
            }
            cx.notify();
            return;
        };
        self.sign_in_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(
                methods::START_COMPANY_CONNECTOR_SIGN_IN,
                serde_json::json!({"connectorKey": connector_key}),
            ).await;
            // If the view closes, or the host response cannot be opened safely,
            // release the newly created session without opening a browser.
            let started_session = result.as_ref().ok()
                .filter(|value| registry_text(value, "status") == "waiting")
                .and_then(|value| value.get("sessionId"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let session_id = this.update(cx, |page, cx| {
                if page.sign_in_generation != generation {
                    return None;
                }
                match result {
                    Ok(value) => page.apply_sign_in_start(value, cx),
                    Err(error) => {
                        if let Some(sign_in) = page.sign_in.as_mut() {
                            sign_in.status = ConnectorSignInStatus::Error;
                            sign_in.message = connector_error_message(&error.to_string()).into();
                        }
                        cx.notify();
                        None
                    }
                }
            }).ok().flatten();
            let Some(session_id) = session_id else {
                if let Some(session_id) = started_session {
                    let _ = engine.client().call(
                        methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN,
                        serde_json::json!({"sessionId": session_id}),
                    ).await;
                }
                return;
            };
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let poll = this.update(cx, |page, _| {
                    page.sign_in.as_ref().filter(|sign_in| {
                        page.sign_in_generation == generation
                            && sign_in.session_id.as_deref() == Some(session_id.as_str())
                            && sign_in.status.active()
                    }).map(|sign_in| !sign_in.cancelling)
                }).ok().flatten();
                match poll {
                    None => break,
                    Some(false) => continue,
                    Some(true) => {}
                }
                let result = engine.client().call(
                    methods::READ_COMPANY_CONNECTOR_SIGN_IN,
                    serde_json::json!({"sessionId": session_id}),
                ).await;
                if this.update(cx, |page, cx| {
                    if page.sign_in_generation != generation || !page.sign_in_active() {
                        return;
                    }
                    match result {
                        Ok(value) => page.apply_sign_in_status(value, cx),
                        Err(_) => {
                            if let Some(sign_in) = page.sign_in.as_mut() {
                                sign_in.message = "Sign-in status is temporarily unavailable. Retrying automatically…".into();
                            }
                            cx.notify();
                        }
                    }
                }).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn apply_sign_in_start(
        &mut self,
        value: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let sign_in = self.sign_in.as_mut()?;
        let key_matches = value
            .get("connectorKey")
            .is_none_or(|key| key.as_str() == Some(sign_in.connector.key.as_str()));
        let provider = registry_text(&value, "provider");
        sign_in.status = ConnectorSignInStatus::Error;
        sign_in.message =
            "The host could not prepare a valid sign-in for this service. Retry sign-in.".into();
        let mut session = None;
        if key_matches {
            match registry_text(&value, "status") {
                "waiting" => {
                    let session_id = registry_text(&value, "sessionId");
                    let url = connector_https_url(registry_text(&value, "authorizationUrl"));
                    if !provider.is_empty()
                        && !session_id.is_empty()
                        && !session_id.chars().any(char::is_control)
                        && let Some(url) = url
                    {
                        sign_in.status = ConnectorSignInStatus::Waiting;
                        sign_in.provider = Some(provider.to_owned());
                        sign_in.session_id = Some(session_id.to_owned());
                        sign_in.authorization_url = Some(url.clone());
                        sign_in.expires_at = value
                            .get("expiresAt")
                            .and_then(serde_json::Value::as_str)
                            .filter(|time| chrono::DateTime::parse_from_rfc3339(time).is_ok())
                            .map(str::to_owned);
                        sign_in.message = "Finish signing in in your browser. This desktop updates automatically.".into();
                        session = sign_in.session_id.clone();
                        cx.open_url(&url);
                    }
                }
                status @ ("setup_required" | "unsupported") => {
                    sign_in.provider = (!provider.is_empty()).then(|| provider.to_owned());
                    sign_in.status = if status == "setup_required" {
                        ConnectorSignInStatus::SetupRequired
                    } else {
                        ConnectorSignInStatus::Unsupported
                    };
                    sign_in.message =
                        sign_in_message(&value, "Provider sign-in is not configured on this host.");
                    sign_in.setup_env = value
                        .get("setupEnv")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_str)
                        .filter(|name| valid_credential_reference(name))
                        .take(16)
                        .map(str::to_owned)
                        .collect();
                    sign_in.setup_url = value
                        .get("setupUrl")
                        .and_then(serde_json::Value::as_str)
                        .and_then(connector_https_url);
                }
                _ => {}
            }
        }
        cx.notify();
        session
    }

    fn apply_sign_in_status(&mut self, value: serde_json::Value, cx: &mut Context<Self>) {
        let Some(sign_in) = self
            .sign_in
            .as_mut()
            .filter(|sign_in| sign_in.status.active())
        else {
            return;
        };
        // READ is scoped by the retained session ID. If the host includes
        // identity fields, they must agree with that same attempt exactly.
        if value
            .get("sessionId")
            .is_some_and(|id| id.as_str() != sign_in.session_id.as_deref())
            || value
                .get("provider")
                .is_some_and(|provider| provider.as_str() != sign_in.provider.as_deref())
            || value
                .get("connectorKey")
                .is_some_and(|key| key.as_str() != Some(sign_in.connector.key.as_str()))
        {
            sign_in.message =
                "The host returned a different sign-in session. Waiting for this service's status…"
                    .into();
            cx.notify();
            return;
        }
        let (status, fallback) = match registry_text(&value, "status") {
            "waiting" => (
                ConnectorSignInStatus::Waiting,
                "Finish signing in in your browser. This desktop updates automatically.",
            ),
            "saving" => (
                ConnectorSignInStatus::Saving,
                "Saving your sign-in in Company OS…",
            ),
            "saved" => (ConnectorSignInStatus::Saved, ""),
            "cancelled" => (
                ConnectorSignInStatus::Cancelled,
                "Sign-in was cancelled. You can retry when ready.",
            ),
            "expired" => (
                ConnectorSignInStatus::Expired,
                "This sign-in expired. Retry to open a new provider sign-in.",
            ),
            "error" => (
                ConnectorSignInStatus::Error,
                "Sign-in could not finish. Retry to begin again.",
            ),
            _ => {
                sign_in.message =
                    "The sign-in status could not be read. Retrying automatically…".into();
                cx.notify();
                return;
            }
        };
        sign_in.status = status;
        sign_in.message = sign_in_message(&value, fallback);
        sign_in.access_verified = value
            .get("accessVerified")
            .or_else(|| value.get("access_verified"))
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        if !status.active() {
            sign_in.cancelling = false;
            sign_in.authorization_url = None;
        }
        if status == ConnectorSignInStatus::Saved {
            let connector = sign_in.connector.clone();
            // Counts or another connector from the same provider cannot
            // establish this service's identity or claim that it was checked.
            let projection = value
                .get("projection")
                .cloned()
                .and_then(|value| serde_json::from_value::<CompanyConnectorsProjection>(value).ok())
                .filter(|projection| {
                    projection.connectors.iter().any(|service| {
                        service.key == connector.key
                            && service.provider_key == connector.provider_key
                    })
                })
                .filter(|projection| {
                    self.projection
                        .as_ref()
                        .is_none_or(|current| current.company_id == projection.company_id)
                });
            // An older catalog read must not overwrite the just-saved reply.
            self.load_task = None;
            self.loading = false;
            if self.selected.as_deref() == Some(connector.key.as_str()) {
                self.filter = ConnectorFilter::All;
            }
            if let Some(projection) = projection {
                self.projection = Some(projection);
                self.ensure_selection(cx);
                self.load_registry(cx);
            } else {
                self.refresh(cx);
            }
        }
        cx.notify();
    }

    fn cancel_connector_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(sign_in) = self
            .sign_in
            .as_mut()
            .filter(|sign_in| sign_in.status.active() && !sign_in.cancelling)
        else {
            return;
        };
        let Some(session_id) = sign_in.session_id.clone() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            sign_in.message = "Reconnect the desktop to Company OS, then retry Cancel.".into();
            cx.notify();
            return;
        };
        sign_in.cancelling = true;
        let generation = self.sign_in_generation;
        self.sign_in_cancel_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(
                methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN,
                serde_json::json!({"sessionId": session_id}),
            ).await;
            // Cancellation can race credential saving. Read the authoritative
            // outcome instead of assuming a successful cancel RPC means cancelled.
            let result = match result {
                Ok(_) => engine.client().call(
                    methods::READ_COMPANY_CONNECTOR_SIGN_IN,
                    serde_json::json!({"sessionId": session_id}),
                ).await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |page, cx| {
                if page.sign_in_generation != generation || !page.sign_in_active() {
                    return;
                }
                if let Some(sign_in) = page.sign_in.as_mut() {
                    sign_in.cancelling = false;
                }
                match result {
                    Ok(value) => page.apply_sign_in_status(value, cx),
                    Err(_) => {
                        if let Some(sign_in) = page.sign_in.as_mut() {
                            sign_in.message = "Cancellation could not be confirmed. Still checking sign-in; you can retry Cancel.".into();
                        }
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    /// The admitted sync endpoint checks sign-in and imports redacted account
    /// records together. No general executor tool runs through a GET preflight.
    fn check_executor_connector(
        &mut self,
        connector: CompanyConnectorProjection,
        spec: ExecutorConnectorSpec,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.action_loading = true;
        self.error = None;
        self.notice = Some("Checking the saved sign-in…".into());
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::SYNC_COMPANY_EXECUTOR_CONNECTOR,
                    serde_json::json!({"namespace": spec.tool_namespace, "syncTools": false}),
                )
                .await;
            let _ = this.update(cx, |page, cx| {
                page.action_loading = false;
                page.notice = None;
                match result {
                    Ok(value) => {
                        if let Some(projection) = value.get("projection").cloned().and_then(|p| {
                            serde_json::from_value::<CompanyConnectorsProjection>(p).ok()
                        }) {
                            let imported_keys = value
                                .pointer("/sync/connectorsUpserted")
                                .and_then(serde_json::Value::as_array);
                            let imported_service = projection
                                .connectors
                                .iter()
                                .find(|service| {
                                    service.key == connector.key
                                        && service.provider_key == connector.provider_key
                                        && imported_keys.is_some_and(|keys| {
                                            keys.iter()
                                                .any(|key| key.as_str() == Some(&service.key))
                                        })
                                })
                                .map(|service| service.key.clone());
                            page.projection = Some(projection);
                            if let Some(key) = imported_service {
                                page.selected = Some(key);
                                page.filter = ConnectorFilter::All;
                                page.search.update(cx, |search, cx| search.set_text("", cx));
                            }
                            page.ensure_selection(cx);
                        } else {
                            page.load(cx);
                        }
                        page.notice =
                            Some(executor_sync_notice(connector_name(&connector), &value).into());
                    }
                    Err(error) => {
                        page.error = Some(connector_error_message(&error.to_string()).into())
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn maybe_search_directory(&mut self, cx: &mut Context<Self>) {
        let query = self.directory_search.read(cx).text().trim().to_owned();
        if query == self.directory_query {
            return;
        }
        self.directory_query = query.clone();
        if query.chars().count() < 3 && !query.is_empty() {
            self.directory_task = None;
            self.directory_loading = false;
            self.directory.clear();
            self.directory_error = None;
            cx.notify();
        } else {
            self.search_directory(query, cx);
        }
    }

    fn search_directory(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.directory_loading = true;
        self.directory_error = None;
        self.directory_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(
                methods::SEARCH_COMPANY_MCP_DIRECTORY, serde_json::json!({"query": query}),
            ).await;
            let _ = this.update(cx, |page, cx| {
                page.directory_loading = false;
                match result {
                    Ok(value) => {
                        page.directory = value.get("results").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                    }
                    Err(_) => {
                        page.directory.clear();
                        page.directory_error = Some("The community directory is unavailable. Your saved services are still accessible.".into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn install_from_directory(&mut self, registry_name: String, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.action_loading = true;
        self.error = None;
        self.notice = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(
                methods::INSTALL_COMPANY_MCP_CONNECTOR, serde_json::json!({"registryName": registry_name}),
            ).await;
            let _ = this.update(cx, |page, cx| {
                page.action_loading = false;
                match result {
                    Ok(value) => {
                        page.set_view(true, cx);
                        // The installed entry is not in the old projection yet.
                        // Preserve its identity through search's edit callback.
                        page.loading = true;
                        page.selected = value.get("connector").and_then(|entry| entry.get("key")).and_then(serde_json::Value::as_str).map(str::to_owned);
                        page.filter = ConnectorFilter::All;
                        page.search.update(cx, |input, cx| input.set_text("", cx));
                        page.refresh(cx);
                        page.advanced_view = true;
                        page.show_directory = false;
                        page.show_add = false;
                        page.compact_detail = true;
                        page.notice = Some("Server added to setup. Review its source, credentials and permissions before connecting.".into());
                        page.search_directory(page.directory_query.clone(), cx);
                    }
                    Err(error) => page.error = Some(connector_error_message(&error.to_string()).into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn submit_add_connector(&mut self, cx: &mut Context<Self>) {
        if !self.show_add || !self.advanced_view || self.action_loading {
            return;
        }
        let key = self.add_key.read(cx).text().trim().to_owned();
        let label = self.add_label.read(cx).text().trim().to_owned();
        let endpoint = self.add_url.read(cx).text().trim().to_owned();
        let command = self.add_command.read(cx).text().trim().to_owned();
        let args_text = self.add_args.read(cx).text().trim().to_owned();
        let credential = self.add_credential.read(cx).text().trim().to_owned();
        let protocol = self.add_protocol.read(cx).text().trim().to_owned();
        let validation = if key.is_empty()
            || key.len() > 64
            || key
                .bytes()
                .next()
                .is_some_and(|b| !b.is_ascii_alphanumeric())
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            Some("Give this server a short ID using lowercase letters, numbers, _ or -.")
        } else if label.is_empty() {
            Some("Enter a display name for this server.")
        } else if self.registry_entry(&key).is_some()
            || self.projection.as_ref().is_some_and(|projection| {
                projection
                    .connectors
                    .iter()
                    .any(|connector| connector.key == key)
            })
        {
            Some("That ID belongs to an existing service. Choose a new ID for this custom server.")
        } else if endpoint.is_empty() == command.is_empty() {
            Some("Choose a remote URL or a local executable. Fill in only the option you use.")
        } else if !credential.is_empty() && !valid_credential_reference(&credential) {
            Some(
                "Use an environment variable name for credentials. Do not paste a password or token.",
            )
        } else if command.contains(char::is_whitespace) {
            Some("Put only the executable in Command. Add its arguments in the separate field.")
        } else if command.is_empty() && !args_text.is_empty() {
            Some("Arguments are for a local executable. Clear them to use a remote URL.")
        } else {
            None
        };
        if let Some(message) = validation {
            self.error = Some(message.into());
            cx.notify();
            return;
        }
        let args: Vec<String> = if args_text.is_empty() {
            Vec::new()
        } else {
            match serde_json::from_str(&args_text) {
                Ok(args) => args,
                Err(_) => {
                    self.error = Some("Arguments must be a JSON list of strings, such as [\"-y\", \"package-name\"].".into());
                    cx.notify();
                    return;
                }
            }
        };
        let mut params = serde_json::json!({"connectorKey": key, "label": label});
        if !command.is_empty() {
            params["command"] = serde_json::json!(command);
            params["args"] = serde_json::json!(args);
            if !credential.is_empty() {
                params["envRefs"] = serde_json::json!([credential]);
            }
        } else {
            params["endpointUrl"] = serde_json::json!(endpoint);
            if !credential.is_empty() {
                params["authMode"] = serde_json::json!("bearer");
                params["credentialRef"] = serde_json::json!(credential);
            }
        }
        if !protocol.is_empty() {
            params["protocolVersion"] = serde_json::json!(protocol);
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.action_loading = true;
        self.error = None;
        self.notice = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::ADD_COMPANY_CONNECTOR, params).await;
            let _ = this.update(cx, |page, cx| {
                page.action_loading = false;
                match result {
                    Ok(_) => {
                        page.set_view(true, cx);
                        page.filter = ConnectorFilter::All;
                        page.search.update(cx, |input, cx| input.set_text("", cx));
                        page.selected = Some(key);
                        page.show_add = false;
                        for input in [&page.add_key, &page.add_label, &page.add_url, &page.add_command, &page.add_args, &page.add_credential, &page.add_protocol] {
                            input.update(cx, |input, cx| input.set_text("", cx));
                        }
                        page.refresh(cx);
                        page.notice = Some("Server setup saved. Review its source before authorizing a connection.".into());
                    }
                    Err(error) => page.error = Some(connector_error_message(&error.to_string()).into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Each lifecycle change is a separate operator action. Never chain trust,
    /// authentication, connection and tool promotion as an implicit setup step.
    fn registry_action(
        &mut self,
        connector_key: String,
        method: &'static str,
        source_digest: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if method == methods::TRUST_COMPANY_MCP_CONNECTOR {
            let Some(digest) = source_digest.as_deref() else {
                return;
            };
            if self.pending_trust.as_ref() != Some(&(connector_key.clone(), digest.to_owned()))
                || self
                    .registry_entry(&connector_key)
                    .is_none_or(|entry| registry_text(entry, "source_digest") != digest)
            {
                self.error =
                    Some("The source changed. Refresh and review it again before trusting.".into());
                cx.notify();
                return;
            }
        }
        let mut params = serde_json::json!({"connectorKey": connector_key});
        if let Some(digest) = source_digest {
            params["sourceDigest"] = serde_json::json!(digest);
        }
        self.action_loading = true;
        self.error = None;
        self.notice = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(method, params).await;
            let _ = this.update(cx, |page, cx| {
                page.action_loading = false;
                page.pending_trust = None;
                match result {
                    Ok(value) => {
                        page.notice = Some(match method {
                            methods::TRUST_COMPANY_MCP_CONNECTOR => "Source trusted. Check credentials next; this has not connected the server.".into(),
                            methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR => {
                                if value.get("requires_browser").and_then(serde_json::Value::as_bool) == Some(true) {
                                    "Browser sign-in is required. Use Connect above to finish with the supported provider.".into()
                                } else { "Saved credential requirements checked. Choose Connect server to establish a connection.".into() }
                            }
                            methods::CONNECT_COMPANY_MCP_CONNECTOR => {
                                if value.get("connector").is_some_and(|entry| registry_text(entry, "connection_state") == "connected") {
                                    "The server connection succeeded. Tool access still requires a permissions review.".into()
                                } else { "The request finished without a confirmed connection. Refresh to inspect its status.".into() }
                            }
                            _ => {
                                let count = value.get("discovered").and_then(serde_json::Value::as_u64).unwrap_or_default();
                                format!("{count} tools found. Review their permissions before allowing agents to use them.").into()
                            }
                        });
                    }
                    Err(error) => page.error = Some(connector_error_message(&error.to_string()).into()),
                }
                // Failures can de-trust a server; reload that fact as well.
                page.load_registry(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_tool_state(
        &mut self,
        connector_key: String,
        tool_name: String,
        governance_state: &'static str,
        effect_class: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if governance_state == "promoted"
            && (self.review_tool.as_ref() != Some(&(connector_key.clone(), tool_name.clone()))
                || !matches!(effect_class, Some("read_only" | "effectful"))
                || self
                    .registry_entry(&connector_key)
                    .is_none_or(|entry| registry_text(entry, "trust_state") != "trusted"))
        {
            self.error = Some("Review the tool and choose its access before approving it.".into());
            cx.notify();
            return;
        }
        self.action_loading = true;
        self.error = None;
        self.notice = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::PROMOTE_COMPANY_MCP_TOOL, serde_json::json!({
                "connectorKey": connector_key, "toolName": tool_name, "governanceState": governance_state,
                "effectClass": effect_class,
            })).await;
            let _ = this.update(cx, |page, cx| {
                page.action_loading = false;
                page.review_tool = None;
                match result {
                    Ok(_) => page.notice = Some("Tool access updated. Refreshing the saved permissions…".into()),
                    Err(error) => page.error = Some(connector_error_message(&error.to_string()).into()),
                }
                page.load_registry(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        primary: bool,
        enabled: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let id: SharedString = id.into();
        let label: SharedString = label.into();
        let action = Rc::new(action);
        let key_action = action.clone();
        div()
            .id(id)
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_description(if enabled { "" } else { "Currently unavailable" })
            .px(px(12.0))
            .py(px(7.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if primary { p.solid } else { p.border })
            .bg(if primary { p.solid } else { p.surface })
            .text_size(px(13.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(if primary { p.on_solid } else { p.ink })
            .opacity(if enabled { 1.0 } else { 0.5 })
            .when(enabled, |el| {
                el.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| {
                        style.bg(if primary {
                            p.solid.opacity(0.9)
                        } else {
                            p.hover
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            key_action(this, cx);
                        }
                    }))
            })
            .child(label)
            .into_any_element()
    }

    fn render_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(sign_in) = self.sign_in.as_ref() else {
            return div().into_any_element();
        };
        let p = ConnectorPalette::new(cx);
        let status = sign_in.status;
        let saved = (status == ConnectorSignInStatus::Saved).then(|| {
            saved_sign_in_presentation(
                self.readiness(&sign_in.connector),
                sign_in.access_verified,
                &sign_in.message,
            )
        });
        let needs_setup = matches!(
            status,
            ConnectorSignInStatus::SetupRequired | ConnectorSignInStatus::Unsupported
        );
        let key = sign_in.connector.key.clone();
        let mut actions = div().flex().flex_wrap().gap(px(8.0));
        if status == ConnectorSignInStatus::Waiting {
            actions = actions.child(self.button(
                "company-connector-sign-in-reopen",
                "Reopen sign-in",
                false,
                !sign_in.cancelling && sign_in.authorization_url.is_some(),
                cx,
                |this, cx| {
                    if let Some(sign_in) = this.sign_in.as_ref().filter(|sign_in| {
                        sign_in.status == ConnectorSignInStatus::Waiting && !sign_in.cancelling
                    }) && let Some(url) = sign_in
                        .authorization_url
                        .as_deref()
                        .and_then(connector_https_url)
                    {
                        cx.open_url(&url);
                    }
                },
            ));
        }
        if status.active() {
            actions = actions.child(self.button(
                "company-connector-sign-in-cancel",
                if sign_in.cancelling {
                    "Cancelling…"
                } else {
                    "Cancel"
                },
                false,
                sign_in.session_id.is_some() && !sign_in.cancelling,
                cx,
                |this, cx| this.cancel_connector_sign_in(cx),
            ));
        } else {
            if status != ConnectorSignInStatus::Saved {
                let can_retry = !self.action_loading
                    && self.projection.as_ref().is_some_and(|projection| {
                        projection
                            .connectors
                            .iter()
                            .any(|connector| sign_in.matches(connector))
                    });
                actions = actions.child(self.button(
                    "company-connector-sign-in-retry",
                    if needs_setup {
                        "Check again"
                    } else {
                        "Retry sign-in"
                    },
                    !needs_setup,
                    can_retry,
                    cx,
                    move |this, cx| {
                        if needs_setup {
                            this.refresh(cx);
                        } else {
                            this.connector_action(key.clone(), cx);
                        }
                    },
                ));
            }
            if matches!(
                status,
                ConnectorSignInStatus::SetupRequired | ConnectorSignInStatus::Unsupported
            ) {
                actions = actions.child(self.button(
                    "company-connector-sign-in-details",
                    if sign_in.setup_details_open {
                        "Hide administrator details"
                    } else {
                        "Administrator details"
                    },
                    false,
                    true,
                    cx,
                    |this, cx| {
                        if let Some(sign_in) = this.sign_in.as_mut() {
                            sign_in.setup_details_open = !sign_in.setup_details_open;
                            cx.notify();
                        }
                    },
                ));
                if sign_in.setup_details_open
                    && let Some(url) = sign_in.setup_url.clone()
                {
                    actions = actions.child(self.button(
                        "company-connector-sign-in-help",
                        "Provider setup help ↗",
                        false,
                        true,
                        cx,
                        move |_, cx| {
                            if let Some(url) = connector_https_url(&url) {
                                cx.open_url(&url);
                            }
                        },
                    ));
                }
                if status == ConnectorSignInStatus::Unsupported && self.advanced_view {
                    let connector = sign_in.connector.clone();
                    actions = actions.child(self.button(
                        "company-connector-sign-in-native-setup",
                        "Connection details",
                        false,
                        !self.action_loading,
                        cx,
                        move |this, cx| this.open_native_connector_setup(connector.clone(), cx),
                    ));
                }
            }
            if status == ConnectorSignInStatus::Saved
                && self.readiness(&sign_in.connector) == ConnectorReadiness::Connected
            {
                actions = actions.child(self.button(
                    "company-connector-return-to-work",
                    "Return to work",
                    true,
                    true,
                    cx,
                    |this, cx| {
                        this.sign_in = None;
                        cx.emit(());
                        cx.notify();
                    },
                ));
            }
            actions = actions.child(self.button(
                "company-connector-sign-in-dismiss",
                "Dismiss",
                false,
                true,
                cx,
                |this, cx| {
                    if !this.sign_in_active() {
                        this.sign_in = None;
                        this.sign_in_task = None;
                        this.sign_in_cancel_task = None;
                        cx.notify();
                    }
                },
            ));
        }
        div()
            .id("company-connector-sign-in-status")
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border)
            .bg(p.wash)
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(match status {
                        ConnectorSignInStatus::Error | ConnectorSignInStatus::Expired => p.red,
                        ConnectorSignInStatus::Saved => p.status_color(saved.as_ref().unwrap().0),
                        ConnectorSignInStatus::SetupRequired => p.amber,
                        _ => p.ink,
                    })
                    .child(format!(
                        "{} · {}",
                        connector_name(&sign_in.connector),
                        if sign_in.cancelling {
                            "Cancelling sign-in…"
                        } else if let Some((_, label, _)) = saved.as_ref() {
                            label
                        } else {
                            status.label()
                        }
                    )),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(19.0))
                    .text_color(p.muted)
                    .child(if needs_setup {
                        SIGN_IN_NOT_ENABLED.to_owned()
                    } else if let Some((_, _, message)) = saved {
                        message
                    } else {
                        sign_in.message.clone()
                    }),
            )
            .when(needs_setup && sign_in.setup_details_open, |el| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(p.muted)
                        .child(sign_in.message.clone()),
                )
            })
            .when(
                sign_in.setup_details_open && !sign_in.setup_env.is_empty(),
                |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(p.muted)
                            .child(format!(
                                "Host configuration needed: {}",
                                sign_in.setup_env.join(", ")
                            )),
                    )
                },
            )
            .when(status == ConnectorSignInStatus::Waiting, |el| {
                el.when_some(sign_in.expires_at.as_deref(), |el, time| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.muted)
                            .child(format!("Expires {}", checked_time(time))),
                    )
                })
            })
            .child(actions)
            .into_any_element()
    }

    fn render_actions(
        &self,
        connector: &CompanyConnectorProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let key = connector.key.clone();
        let oauth = connector_uses_oauth(connector);
        let has_account = self.projection.as_ref().is_some_and(|projection| {
            projection
                .accounts
                .iter()
                .any(|account| account_matches_connector(account, connector))
        });
        let needs_reconnect = self.projection.as_ref().is_some_and(|projection| {
            projection.accounts.iter().any(|account| {
                account_matches_connector(account, connector)
                    && connector_account_needs_attention(account)
            })
        });
        if self.sign_in.as_ref().is_some_and(|sign_in| {
            sign_in.matches(connector)
                && (sign_in.status != ConnectorSignInStatus::Saved || !has_account)
        }) {
            return self.render_sign_in(cx);
        }
        let setup = self
            .sign_in_setup
            .as_ref()
            .filter(|_| self.sign_in_setup_key.as_deref() == Some(key.as_str()));
        let setup_status = setup
            .and_then(|result| result.as_ref().ok())
            .and_then(|value| value["status"].as_str());
        let checking = oauth && setup.is_none();
        let unavailable = oauth && matches!(setup_status, Some("setup_required" | "unsupported"));
        // Unknown and failed readiness replies never enable Start.
        let ready = oauth && setup_status == Some("ready");
        let custom = self.registry_entry(&key).is_some_and(registry_is_custom);
        let mut actions = div().flex().flex_wrap().gap(px(8.0));
        let guidance;
        if unavailable {
            let details_key = key.clone();
            guidance = Some(SIGN_IN_NOT_ENABLED.to_owned());
            actions = actions
                .child(self.button(
                    format!("company-connector-setup-details-{key}"),
                    "Administrator details",
                    false,
                    !self.sign_in_active(),
                    cx,
                    move |this, cx| this.show_sign_in_setup(&details_key, cx),
                ))
                .child(self.button(
                    format!("company-connector-setup-refresh-{key}"),
                    "Check again",
                    false,
                    !self.loading && !self.action_loading,
                    cx,
                    |this, cx| this.refresh(cx),
                ));
        } else if oauth && !ready {
            guidance = (!checking).then(|| "Sign-in availability could not be checked.".to_owned());
            actions = actions.child(self.button(
                format!("company-connector-setup-check-{key}"),
                if checking {
                    "Checking sign-in…"
                } else {
                    "Check again"
                },
                false,
                !checking && !self.action_loading,
                cx,
                |this, cx| this.refresh(cx),
            ));
        } else {
            let label = if oauth {
                if needs_reconnect {
                    "Reconnect"
                } else if has_account {
                    "Add account"
                } else {
                    "Connect"
                }
            } else if custom {
                "Review server setup"
            } else {
                "View connection details"
            };
            guidance = (oauth && !has_account).then(|| {
                format!(
                    "Continue with {} in your browser to approve access.",
                    connector_provider_name(connector)
                )
            });
            actions = actions.child(self.button(
                format!("company-connector-connect-{key}"),
                label,
                !has_account,
                !self.action_loading && !self.sign_in_active(),
                cx,
                move |this, cx| this.connector_action(key.clone(), cx),
            ));
        }
        // There is no account disconnect RPC. Do not imply that cancelling an
        // OAuth attempt revokes a saved account or add a non-functional action.
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .when_some(guidance, |el, guidance| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(p.muted)
                        .child(guidance),
                )
            })
            .child(actions)
            .into_any_element()
    }

    fn render_service_requirements(
        &self,
        connector: &CompanyConnectorProjection,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let auth = connector.auth_mode.trim().to_ascii_lowercase();
        let (auth_label, requirement) = match auth.as_str() {
            "api_key" => (
                "API key",
                "An API key must be configured in company credential setup for this service.",
            ),
            "bearer" => (
                "Access token",
                "An access token must be configured in company credential setup for this service.",
            ),
            "password" => (
                "Account credentials",
                "Account credentials must be configured in company credential setup for this service.",
            ),
            "none" => (
                "None",
                "The catalog does not require credentials for this service.",
            ),
            "external" => (
                "External authentication",
                "Authentication is managed externally. Ask a company administrator to review this provider's credential setup.",
            ),
            _ => (
                if auth.is_empty() {
                    "Not reported"
                } else {
                    connector.auth_mode.as_str()
                },
                "The catalog does not describe credential requirements for this authentication mode. Ask a company administrator to confirm them.",
            ),
        };
        let entry = self.registry_entry(&connector.key);
        let credential_ref = entry
            .map(|entry| registry_text(entry, "credential_ref"))
            .filter(|reference| valid_credential_reference(reference));
        let scopes: Vec<_> = entry
            .and_then(|entry| entry.get("scopes"))
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .filter(|scope| !scope.trim().is_empty())
            .take(16)
            .collect();
        div().flex().flex_col().gap(px(12.0))
            .child(div().flex().flex_wrap().gap(px(16.0))
                .child(connector_fact("Service", &connector.key, p.ink, p.muted))
                .child(connector_fact("Provider", &connector.provider_key, p.ink, p.muted))
                .child(connector_fact("Authentication", auth_label, p.ink, p.muted)))
            .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted).child(requirement))
            .when(auth != "none", |el| el.child(
                div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted)
                    .child("A company administrator can configure or update the credentials. Refresh Connectors after changes; saved credentials alone do not verify access.")))
            .when_some(credential_ref, |el, reference| el.child(
                connector_fact("Reported credential reference", reference, p.ink, p.muted)))
            .when(!scopes.is_empty(), |el| el.child(
                connector_fact("Required permissions", &scopes.join(", "), p.ink, p.muted)))
            .when(!connector.notes.trim().is_empty(), |el| el.child(
                connector_fact("Catalog notes", &connector.notes, p.ink, p.muted)))
            .when_some(self.registry_error.clone(), |el, message| el.child(
                div().text_size(px(12.0)).text_color(p.muted).child(message)))
            .into_any_element()
    }

    fn render_add_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let field = |label: &'static str, input: Entity<ComposerInput>| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .w_full()
                .min_w_0()
                .child(div().text_size(px(12.0)).text_color(p.muted).child(label))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .min_h(px(38.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.surface)
                        .child(input),
                )
        };
        div().flex().flex_col().gap(px(14.0)).pt(px(16.0)).border_t_1().border_color(p.border)
            .child(div().text_size(px(16.0)).font_weight(gpui::FontWeight::MEDIUM).child("Add a custom server"))
            .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                .child("MCP connects custom tools to your company. Save setup first, then explicitly review and trust the source before connecting."))
            .child(field("Server ID", self.add_key.clone()))
            .child(field("Display name", self.add_label.clone()))
            .child(field("Remote server URL", self.add_url.clone()))
            .child(div().text_size(px(12.0)).text_color(p.muted).child("For a local server, leave the URL empty and enter an executable below."))
            .child(field("Local command", self.add_command.clone()))
            .child(field("Command arguments (JSON list, optional)", self.add_args.clone()))
            .child(field("Credential reference (environment variable name, optional)", self.add_credential.clone()))
            .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(p.muted)
                .child("Only the variable name is saved here. Remote servers use it as a bearer credential; local servers receive the named environment variable. Manage the secret in the host's credential setup."))
            .child(field("Protocol version (optional)", self.add_protocol.clone()))
            .child(div().flex().flex_wrap().gap(px(8.0))
                .child(self.button("company-connectors-add-submit", "Save server setup", true, !self.action_loading, cx,
                    |this, cx| this.submit_add_connector(cx)))
                .child(self.button("company-connectors-add-cancel", "Cancel", false, !self.action_loading, cx,
                    |this, cx| { this.show_add = false; cx.notify(); })))
            .into_any_element()
    }

    fn render_directory(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let mut panel = div().flex().flex_col().gap(px(12.0))
            .child(div().text_size(px(16.0)).font_weight(gpui::FontWeight::MEDIUM).child("Community servers"))
            .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                .child("Published by external developers. Adding a server saves setup; it does not trust the source or grant agents access."))
            .child(div().w_full().min_h(px(38.0)).px(px(8.0)).border_1().border_color(p.border).rounded(px(8.0)).child(self.directory_search.clone()))
            .when_some(self.directory_error.clone(), |el, error| el.child(div().text_size(px(13.0)).text_color(p.red).child(error)))
            .when(self.directory_loading, |el| el.child(div().text_size(px(13.0)).text_color(p.muted).child("Searching community servers…")))
            .when(!self.directory_loading && self.directory_error.is_none() && directory_entries_empty(&self.directory), |el| {
                el.child(div().text_size(px(13.0)).text_color(p.muted).child(
                    if !self.directory_query.is_empty() && self.directory_query.chars().count() < 3 {
                        "Enter at least three characters to search."
                    } else { "No community servers match. Try a different name." }))
            });
        for (index, entry) in self.directory.iter().enumerate() {
            let name = registry_text(entry, "registry_name").to_owned();
            let title = registry_text(entry, "title");
            let title = if title.is_empty() {
                name.as_str()
            } else {
                title
            }
            .to_owned();
            let description: String = registry_text(entry, "description")
                .chars()
                .take(200)
                .collect();
            let installed = entry
                .get("installed")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .py(px(16.0))
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(19.0))
                            .text_color(p.muted)
                            .child(description),
                    )
                    .child(div().flex().child(self.button(
                        format!("company-directory-install-{index}"),
                        if installed {
                            "Added to setup"
                        } else {
                            "Add to setup"
                        },
                        false,
                        !installed && !self.action_loading && !name.is_empty(),
                        cx,
                        move |this, cx| this.install_from_directory(name.clone(), cx),
                    ))),
            );
        }
        panel.into_any_element()
    }

    fn render_server_setup(
        &self,
        connector: &CompanyConnectorProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let Some(entry) = self
            .registry_entry(&connector.key)
            .filter(|entry| registry_is_custom(entry))
        else {
            return div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                .child("Product sign-in and account settings use the setup action above. Custom MCP configuration is shown here only for saved custom servers.").into_any_element();
        };
        let key = connector.key.clone();
        let digest = registry_text(entry, "source_digest").to_owned();
        let trusted = registry_text(entry, "trust_state") == "trusted";
        let auth_ready = matches!(registry_text(entry, "auth_state"), "ready" | "not_required");
        let source_name = registry_text(entry, "registry_name");
        let source = if !source_name.is_empty() {
            source_name.to_owned()
        } else if registry_text(entry, "transport") == "stdio" {
            "Local executable configuration".into()
        } else {
            "Remote server configuration".into()
        };
        let review_matches = self
            .pending_trust
            .as_ref()
            .is_some_and(|(selected, approved)| selected == &key && approved == &digest);
        let review_key = key.clone();
        let review_digest = digest.clone();
        let auth_key = key.clone();
        let connect_key = key.clone();
        let discover_key = key.clone();
        let mut panel = div().flex().flex_col().gap(px(12.0))
            .child(div().text_size(px(16.0)).font_weight(gpui::FontWeight::MEDIUM).child(format!("{} · server setup", connector.label)))
            .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                .child("Review each step separately. Trust applies to this source version; connecting does not approve its tools."))
            .child(div().flex().flex_wrap().gap(px(16.0))
                .child(connector_fact("Source", &source, p.ink, p.muted))
                .child(connector_fact("Trust", if trusted { "Trusted" } else { "Review required" }, p.ink, p.muted))
                .child(connector_fact("Credentials", if auth_ready { "Requirements checked" } else { "Check required" }, p.ink, p.muted)))
            .child(div().flex().flex_wrap().gap(px(8.0))
                .child(self.button("company-connectors-review-source", if trusted { "Review trusted source" } else { "Review source" }, !trusted && !review_matches,
                    !self.action_loading && !digest.is_empty(), cx, move |this, cx| {
                        this.pending_trust = Some((review_key.clone(), review_digest.clone()));
                        cx.notify();
                    }))
                .child(self.button("company-connectors-authenticate", "Check credentials", trusted && !auth_ready && !review_matches, !self.action_loading && trusted, cx,
                    move |this, cx| this.registry_action(auth_key.clone(), methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR, None, cx)))
                .child(self.button("company-connectors-connect-server", "Connect server", trusted && auth_ready && !review_matches, !self.action_loading && trusted && auth_ready, cx,
                    move |this, cx| this.registry_action(connect_key.clone(), methods::CONNECT_COMPANY_MCP_CONNECTOR, None, cx))))
            .when(!registry_text(entry, "last_connection_error").is_empty(), |el| el.child(
                div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.red)
                    .child(connector_error_message(registry_text(entry, "last_connection_error")))))
            .when(review_matches, |el| {
                let approve_key = key.clone();
                let approve_digest = digest.clone();
                let source_config = company_os_viewport::redact_json(serde_json::json!({
                    "transport": entry.get("transport"),
                    "endpoint_url": entry.get("endpoint_url"),
                    "command": entry.get("command"),
                    "args": entry.get("args"),
                    "credential_ref": entry.get("credential_ref"),
                    "env_refs": entry.get("env_refs"),
                    "protocol_version": entry.get("protocol_version"),
                    "source_version": entry.get("source_version"),
                }));
                el.child(div().py(px(14.0)).border_t_1().border_color(p.border).flex().flex_col().gap(px(10.0))
                    .child(div().text_size(px(14.0)).font_weight(gpui::FontWeight::MEDIUM).child("Review this exact source"))
                    .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                        .child("Trust allows Company OS to contact this server, or run its local executable, when you connect. Confirm the source before continuing."))
                    .child(div().id("company-connectors-source-configuration").w_full().min_w_0().overflow_x_scroll().text_size(px(12.0)).text_color(p.muted).child(serde_json::to_string_pretty(&source_config).unwrap_or_default()))
                    .child(div().id("company-connectors-source-digest").overflow_x_scroll().text_size(px(12.0)).text_color(p.ink).child(digest.clone()))
                    .child(div().flex().flex_wrap().gap(px(8.0))
                        .child(self.button("company-connectors-trust-source", "Trust this source", true, !self.action_loading && !trusted, cx,
                            move |this, cx| this.registry_action(approve_key.clone(), methods::TRUST_COMPANY_MCP_CONNECTOR, Some(approve_digest.clone()), cx)))
                        .child(self.button("company-connectors-trust-cancel", "Close review", false, !self.action_loading, cx,
                            |this, cx| { this.pending_trust = None; cx.notify(); }))))
            })
            .child(div().flex().flex_col().gap(px(10.0)).pt(px(10.0)).border_t_1().border_color(p.border)
                .child(div().text_size(px(14.0)).font_weight(gpui::FontWeight::MEDIUM).child("Tools and permissions"))
                .child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.muted)
                    .child("List what this server offers, then review each tool's access. No permission is selected for you."))
                .child(div().flex().child(self.button("company-connectors-discover", "Find tools", false, !self.action_loading && trusted && auth_ready, cx,
                    move |this, cx| this.registry_action(discover_key.clone(), methods::DISCOVER_COMPANY_MCP_TOOLS, None, cx)))));
        let tools = entry.get("tools").and_then(serde_json::Value::as_array);
        if tools.is_none_or(|tools| tools.is_empty()) {
            panel = panel.child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.muted)
                    .child("No tools have been discovered for this server."),
            );
        }
        for (index, tool) in tools.into_iter().flatten().enumerate() {
            let name = registry_text(tool, "tool_name").to_owned();
            let display = registry_text(tool, "display_name");
            let display = if display.is_empty() {
                name.as_str()
            } else {
                display
            }
            .to_owned();
            let state = registry_text(tool, "governance_state");
            let label = match state {
                "promoted" => "Approved",
                "blocked" => "Blocked",
                _ => "Review required",
            };
            let tool_key = key.clone();
            let review_name = name.clone();
            let block_key = key.clone();
            let block_name = name.clone();
            let review_matches = self.review_tool.as_ref() == Some(&(key.clone(), name.clone()));
            let description: String = registry_text(tool, "description")
                .chars()
                .take(400)
                .collect();
            panel = panel.child(
                div().flex().flex_col().gap(px(8.0)).py(px(12.0)).border_t_1().border_color(p.border)
                    .child(div().text_size(px(14.0)).child(display))
                    .child(div().text_size(px(12.0)).text_color(p.muted).child(format!(
                        "{label} · {}", match registry_text(tool, "effect_class") {
                            "read_only" => "Read access", "effectful" => "Can change data", _ => "Proposals only"
                        }
                    )))
                    .child(div().flex().flex_wrap().gap(px(8.0))
                        .child(self.button(format!("company-connectors-tool-review-{index}"), "Review permissions", false, !self.action_loading, cx,
                            move |this, cx| { this.review_tool = Some((tool_key.clone(), review_name.clone())); cx.notify(); }))
                        .child(self.button(format!("company-connectors-tool-block-{index}"), "Block tool", false, !self.action_loading && state != "blocked", cx,
                            move |this, cx| this.set_tool_state(block_key.clone(), block_name.clone(), "blocked", None, cx))))
                    .when(review_matches, |el| {
                        let read_key = key.clone();
                        let read_name = name.clone();
                        let effect_key = key.clone();
                        let effect_name = name.clone();
                        el.child(div().py(px(12.0)).flex().flex_col().gap(px(10.0))
                            .child(div().text_size(px(13.0)).line_height(px(19.0)).child(description))
                            .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(p.muted)
                                .child("Choose access only after reviewing the tool's behavior. Read access is for tools that cannot change data. Tools that send, spend or edit need permission to make changes."))
                            .child(div().flex().flex_wrap().gap(px(8.0))
                                .child(self.button(format!("company-connectors-tool-read-{index}"), "Approve read access", false, trusted && !self.action_loading, cx,
                                    move |this, cx| this.set_tool_state(read_key.clone(), read_name.clone(), "promoted", Some("read_only"), cx)))
                                .child(self.button(format!("company-connectors-tool-effect-{index}"), "Approve changes", false, trusted && !self.action_loading, cx,
                                    move |this, cx| this.set_tool_state(effect_key.clone(), effect_name.clone(), "promoted", Some("effectful"), cx)))
                                .child(self.button(format!("company-connectors-tool-cancel-{index}"), "Close review", false, !self.action_loading, cx,
                                    |this, cx| { this.review_tool = None; cx.notify(); }))))
                    }),
            );
        }
        panel.into_any_element()
    }

    fn view_tab(&self, tab: ConnectorTab, cx: &mut Context<Self>) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let (id, label, active) = match tab {
            ConnectorTab::Accounts => (
                "company-connectors-accounts-view",
                "Accounts",
                !self.advanced_view && !self.sources.visible,
            ),
            ConnectorTab::Sources => (
                "company-connectors-sources-view",
                "Data sources",
                self.sources.visible,
            ),
            ConnectorTab::Advanced => (
                "company-connectors-advanced-view",
                "Developer",
                self.advanced_view && !self.sources.visible,
            ),
        };
        div()
            .id(id)
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_description(if active { "Selected view" } else { "" })
            .tab_index(0)
            .pb(px(10.0))
            .border_b_1()
            .border_color(if active { p.ink } else { p.border })
            .text_size(px(13.0))
            .font_weight(if active {
                gpui::FontWeight::MEDIUM
            } else {
                gpui::FontWeight::NORMAL
            })
            .text_color(if active { p.ink } else { p.muted })
            .cursor_pointer()
            .hover(move |style| style.text_color(p.ink))
            .on_click(cx.listener(move |this, _, _, cx| this.select_tab(tab, cx)))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.select_tab(tab, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }

    fn disclosure(
        &self,
        id: &'static str,
        label: &'static str,
        expanded: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let action = Rc::new(action);
        let key_action = action.clone();
        div()
            .id(id)
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_description(if expanded { "Expanded" } else { "Collapsed" })
            .tab_index(0)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .py(px(12.0))
            .text_size(px(13.0))
            .text_color(p.muted)
            .cursor_pointer()
            .hover(move |style| style.text_color(p.ink))
            .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    key_action(this, cx);
                }
            }))
            .child(label)
            .child(if expanded { "−" } else { "+" })
            .into_any_element()
    }

    fn render_service_detail(
        &self,
        connector: &CompanyConnectorProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let account_connector = self.is_account(connector);
        let custom = self
            .registry_entry(&connector.key)
            .is_some_and(registry_is_custom);
        let readiness = self.readiness(connector);
        let details_open = self.details_for.as_deref() == Some(connector.key.as_str());
        let details_key = connector.key.clone();
        let accounts = self
            .projection
            .as_ref()
            .map(|p| p.accounts.as_slice())
            .unwrap_or_default();
        div()
            .id("company-connectors-detail")
            .w_full().min_w_0().flex().flex_col().gap(px(24.0))
            .child(
                div().flex().flex_col().gap(px(10.0))
                    .child(div().flex().items_center().gap(px(12.0))
                        .child(crate::icons::icon(connector_brand_icon(connector))
                            .size(px(24.0)).text_color(p.ink))
                        .child(div().flex_1().min_w_0().text_size(px(24.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(connector_name(connector).to_owned())))
                    .child(div().text_size(px(14.0)).line_height(px(22.0))
                        .text_color(p.muted).child(connector_description(connector)))
                    .when(!account_connector, |el| el.child(div().text_size(px(12.0))
                        .text_color(p.status_color(readiness)).child(readiness.label()))),
            )
            // Identity and saved sign-in state are the main account content.
            // Permission strings and diagnostic timestamps stay secondary.
            .when(account_connector, |el| el.child(connector_accounts(connector, accounts, p, false)))
            .when(!custom || connector_uses_oauth(connector), |el| {
                el.child(self.render_actions(connector, cx))
            })
            .when(account_connector, |el| el.child(
                div().flex().flex_col().gap(px(8.0))
                    .child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::MEDIUM)
                        .child("Use with your agents"))
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted)
                        .child(if connector.native_tool_count > 0 {
                            format!("{} Read-only access.", connector.notes)
                        } else if connector.catalog_tools > 0 && connector.key != "google_ads" {
                            "Use this account through your company's configured integration, with its approved permissions.".into()
                        } else {
                            "This app also needs a configured integration before your agents can use it.".into()
                        }))))
            .when(custom && self.advanced_view, |el| el.child(self.render_server_setup(connector, cx)))
            .child(
                div().border_t_1().border_color(p.border)
                    .child(self.disclosure(
                        "company-connectors-account-details",
                        if account_connector { "Permissions and activity" } else { "Connection details" },
                        details_open, cx,
                        move |this, cx| {
                            this.details_for = if details_open { None } else { Some(details_key.clone()) };
                            cx.notify();
                        },
                    ))
                    .when(details_open, |el| el.child(
                        div().pb(px(16.0)).flex().flex_col().gap(px(16.0))
                            .when(!account_connector, |el| el.child(
                                div().text_size(px(13.0)).line_height(px(20.0))
                                    .text_color(p.muted).child(readiness.explanation())))
                            .when(!connector_uses_oauth(connector) && !custom, |el| {
                                el.child(self.render_service_requirements(connector, cx))
                            })
                            .child(connector_accounts(connector, accounts, p, true))
                            .when(account_connector && connector.key == "google_ads", |el| el.child(
                                connector_fact("Administrator details",
                                    "Agent access requires a Google Ads developer token and the existing Executor integration.",
                                    p.ink, p.muted)))
                            // Legacy infrastructure import stays in Developer.
                            .when_some(self.host_sign_in_spec(connector).filter(|_| self.advanced_view), |el, spec| {
                                let connector = connector.clone();
                                el.child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(p.muted)
                                    .child("Import an existing Executor sign-in. This imports account details without testing permissions."))
                                    .child(div().flex().child(self.button(
                                        format!("company-connector-check-{}", connector.key),
                                        "Import legacy sign-in", false, !self.action_loading && !self.sign_in_active(), cx,
                                        move |this, cx| this.check_executor_connector(connector.clone(), spec.clone(), cx),
                                    )))
                            }),
                    )),
            )
            .into_any_element()
    }

    fn filter_chip(&self, filter: ConnectorFilter, cx: &mut Context<Self>) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let active = self.filter == filter;
        let label = if !self.advanced_view && filter == ConnectorFilter::Available {
            "To set up"
        } else {
            filter.label()
        };
        div()
            .id(SharedString::from(format!(
                "company-connectors-filter-{}",
                filter.label().to_ascii_lowercase().replace(' ', "-")
            )))
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_description(if active { "Selected filter" } else { "" })
            .tab_index(0)
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(5.0))
            .when(active, |el| el.bg(p.wash))
            .focus_visible(|style| style.bg(p.hover).border_1().border_color(p.muted))
            .text_size(px(12.0))
            .text_color(if active { p.ink } else { p.muted })
            .cursor_pointer()
            .hover(move |style| style.bg(p.hover).text_color(p.ink))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = filter;
                this.ensure_selection(cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.filter = filter;
                    this.ensure_selection(cx);
                    cx.notify();
                }
            }))
            .child(label)
            .into_any_element()
    }
}

impl Render for ConnectorsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_sign_in_setup(cx);
        let p = ConnectorPalette::new(cx);
        let sources = self.sources.visible;
        let advanced = self.advanced_view && !sources;
        let directory = advanced && self.show_directory;
        let adding = advanced && self.show_add && !directory;
        let refreshing = if sources {
            self.sources.task.is_some()
        } else {
            self.directory_loading
        };
        let refresh_enabled = !refreshing && (sources || (!self.loading && !self.action_loading));
        // At compact widths, preserve list → detail navigation and leave room
        // for the shell. Forms and provider approval remain separate surfaces.
        let compact = f32::from(window.viewport_size().width) < 1000.0;
        let show_list = !compact || !self.compact_detail;
        let visible = self.visible_connectors(cx);
        let initial = self.projection.is_none();
        let pending = self.loading && initial;
        let failed = initial && self.error.is_some();
        let selected = self
            .selected_connector()
            .filter(|connector| self.is_account(connector) != advanced);
        let sign_in_elsewhere = self.sign_in.as_ref().is_some_and(|sign_in| {
            (sign_in.status.active() || sign_in.status == ConnectorSignInStatus::Saved)
                && (sources
                    || directory
                    || adding
                    || (compact && !self.compact_detail)
                    || selected
                        .as_ref()
                        .is_none_or(|connector| !sign_in.matches(connector)))
        });
        let mut rows = Vec::new();
        for connector in &visible {
            let key = connector.key.clone();
            let key_selection = key.clone();
            let row_id = format!("company-connector-{key}");
            let active = self.selected.as_deref() == Some(key.as_str());
            let readiness = self.readiness(connector);
            let status = if advanced {
                readiness.label()
            } else {
                self.account_status_label(connector)
            };
            let linked: Vec<_> = self
                .projection
                .as_ref()
                .into_iter()
                .flat_map(|projection| projection.accounts.iter())
                .filter(|account| account_matches_connector(account, connector))
                .collect();
            let identity = linked.first().map(|account| {
                if linked.len() > 1 {
                    format!("{} +{}", account_identity(account), linked.len() - 1)
                } else {
                    account_identity(account).to_owned()
                }
            });
            rows.push(
                div()
                    .id(SharedString::from(row_id.clone()))
                    .debug_selector(move || row_id.clone())
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(match identity.as_deref() {
                        Some(identity) => {
                            format!("{} · {} · {}", connector_name(connector), identity, status)
                        }
                        None => format!("{} · {}", connector_name(connector), status),
                    }))
                    .tab_index(0)
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .py(px(14.0))
                    .rounded(px(6.0))
                    .when(active, |el| el.bg(p.wash))
                    .focus_visible(|style| style.border_1().border_color(p.muted))
                    .cursor_pointer()
                    .hover(move |style| style.bg(p.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(key.clone());
                        this.compact_detail = true;
                        this.pending_trust = None;
                        this.review_tool = None;
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.selected = Some(key_selection.clone());
                            this.compact_detail = true;
                            this.pending_trust = None;
                            this.review_tool = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        crate::icons::icon(connector_brand_icon(connector))
                            .size(px(20.0))
                            .flex_shrink_0()
                            .text_color(p.ink),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .line_height(px(20.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(connector_name(connector).to_owned()),
                            )
                            .when_some(identity.filter(|_| !advanced), |el, identity| {
                                el.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(p.muted)
                                        .child(identity),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.status_color(readiness))
                                    .child(status),
                            ),
                    )
                    .when(compact, |el| {
                        el.child(div().text_size(px(16.0)).text_color(p.muted).child("›"))
                    })
                    .into_any_element(),
            );
        }
        let searching = !self.search.read(cx).text().trim().is_empty();
        let filtered = searching || self.filter != ConnectorFilter::All;
        let empty = match self.filter {
            _ if searching => "No matching connectors. Try a different name.",
            ConnectorFilter::Connected => "No verified connections yet.",
            ConnectorFilter::SetupSaved => "No saved setups.",
            ConnectorFilter::Available => "No services left to set up.",
            ConnectorFilter::Attention => "No connections need attention.",
            ConnectorFilter::All if advanced => "Add a server or browse the community directory.",
            ConnectorFilter::All => "No account services are enabled for this company.",
        };
        let list = div()
            .id("company-connectors-registry-scroll")
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .py(px(12.0))
            .when(!compact && !rows.is_empty(), |el| {
                el.w(px(252.0)).flex_shrink_0().pr(px(12.0))
            })
            .when(compact || rows.is_empty(), |el| el.w_full())
            .when(pending, |el| {
                el.child(
                    div()
                        .debug_selector(|| "connector-list-loading".to_owned())
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .px(px(10.0))
                        .py(px(14.0))
                        .text_size(px(13.0))
                        .text_color(p.muted)
                        .child(if advanced {
                            "Checking servers…"
                        } else {
                            "Checking accounts…"
                        })
                        .children([112., 150., 100.].into_iter().map(|width| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .child(div().size(px(24.)).rounded(px(6.)).bg(p.wash))
                                .child(div().w(px(width)).h(px(10.)).rounded(px(5.)).bg(p.wash))
                        })),
                )
            })
            .when(rows.is_empty() && !initial, |el| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(20.0))
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .text_color(p.muted)
                        .child(empty)
                        .when(filtered, |el| {
                            el.child(div().flex().mt(px(12.)).child(self.button(
                                "company-connectors-clear",
                                "Show all",
                                false,
                                true,
                                cx,
                                |this, cx| {
                                    this.filter = ConnectorFilter::All;
                                    this.search.update(cx, |input, cx| input.set_text("", cx));
                                    this.ensure_selection(cx);
                                    cx.notify();
                                },
                            )))
                        }),
                )
            })
            .children(rows);

        div().id("company-os-connectors").size_full().flex().flex_col().overflow_hidden()
            .bg(p.surface).pt(px(Theme::TITLEBAR_HEIGHT + 20.0)).pb(px(16.0)).px(px(24.0))
            .text_color(p.ink)
            .child(
                div().w_full().max_w(px(1120.0)).mx_auto().flex_1().min_h_0().min_w_0()
                    .flex().flex_col().gap(px(16.0))
                    .child(
                        div().flex().flex_shrink_0().flex_wrap().items_center().justify_between().gap(px(10.0))
                            .child(div().text_size(px(22.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Connectors"))
                            .child(self.button(
                                "company-connectors-refresh",
                                if refreshing { "Refreshing…" } else if !sources && failed { "Try again" } else { "Refresh" },
                                false, refresh_enabled, cx,
                                |this, cx| {
                                    if this.sources.visible {
                                        this.load_sources(cx);
                                    } else {
                                        this.notice = None;
                                        this.refresh(cx);
                                    }
                                },
                            )),
                    )
                    .child(div().flex().flex_wrap().flex_shrink_0().gap(px(20.0))
                        .child(self.view_tab(ConnectorTab::Accounts, cx))
                        .child(self.view_tab(ConnectorTab::Sources, cx))
                        .child(self.view_tab(ConnectorTab::Advanced, cx)))
                    .when(advanced, |el| el.child(
                        div().flex().flex_col().flex_shrink_0().gap(px(12.0))
                            .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted)
                                .child("Custom MCP servers, community packages and credential configuration."))
                            .child(div().flex().flex_wrap().gap(px(8.0))
                                .child(self.button(
                                    "company-connectors-browse",
                                    if directory { "Back to developer connectors" } else { "Browse community servers" },
                                    false, !self.action_loading, cx,
                                    |this, cx| {
                                        this.show_directory = !this.show_directory;
                                        if this.show_directory {
                                            this.search_directory(this.directory_query.clone(), cx);
                                        } else {
                                            this.directory_task = None;
                                            this.directory_loading = false;
                                        }
                                        cx.notify();
                                    },
                                ))
                                .child(self.button(
                                    "company-connectors-add-chip",
                                    if adding { "Hide custom form" } else { "Add custom server" },
                                    false, !self.action_loading, cx,
                                    |this, cx| {
                                        this.show_add = !this.show_add || this.show_directory;
                                        this.show_directory = false;
                                        this.pending_trust = None;
                                        this.review_tool = None;
                                        cx.notify();
                                    },
                                )))
                            .when_some(self.registry_error.clone().filter(|_| !initial && !self.loading), |el, error| el.child(
                                div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.red).child(error))),
                    ))
                    // A pending sign-in stays cancellable when browsing another
                    // connector or returning to the compact list. It appears
                    // inline once, when its own detail is visible.
                    .when(sign_in_elsewhere, |el| el.child(self.render_sign_in(cx)))
                    .when(sources, |el| el.child(self.render_sources(cx)))
                    .when_some(self.error.clone().filter(|_| !sources), |el, error| el.child(
                        div().debug_selector(|| "connector-load-error".to_owned())
                            .flex_shrink_0().text_size(px(13.0)).line_height(px(20.0)).text_color(p.red).child(error)))
                    .when_some(self.notice.clone().filter(|_| !sources), |el, notice| el.child(
                        div().flex_shrink_0().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted).child(notice)))
                    .when(self.action_loading, |el| el.child(
                        div().flex_shrink_0().text_size(px(12.0)).text_color(p.muted).child("Working…")))
                    .when(!sources && !directory && !adding && show_list && !failed, |el| el.child(
                        div().flex_shrink_0().flex().flex_col().gap(px(10.0))
                            .child(div().w_full().min_w_0().min_h(px(36.0)).px(px(10.0)).rounded(px(6.0))
                                .border_1().border_color(p.border).child(self.search.clone()))
                            .child(div().flex().flex_wrap().gap(px(3.0)).children(
                                [ConnectorFilter::All, ConnectorFilter::Connected, ConnectorFilter::SetupSaved,
                                    ConnectorFilter::Available, ConnectorFilter::Attention]
                                    .into_iter().filter(|filter| advanced || *filter != ConnectorFilter::SetupSaved)
                                    .map(|filter| self.filter_chip(filter, cx)))),
                    ))
                    .when(!sources && !directory && !adding && compact && self.compact_detail, |el| el.child(
                        div().flex().flex_shrink_0().child(self.button(
                            "company-connectors-back", if advanced { "‹ Developer connectors" } else { "‹ Accounts" },
                            false, true, cx, |this, cx| { this.compact_detail = false; cx.notify(); },
                        )),
                    ))
                    .when(directory || adding, |el| el.child(
                        div().id("company-connectors-directory-scroll").flex_1().min_h_0().min_w_0()
                            .overflow_y_scroll().border_t_1().border_color(p.border).pt(px(20.0))
                            .child(if directory { self.render_directory(cx) } else { self.render_add_panel(cx) }),
                    ))
                    .when(!sources && !directory && !adding, |el| el.child(
                        div().flex_1().min_h_0().min_w_0().flex().border_t_1().border_color(p.border)
                            .when(show_list, |el| el.child(list))
                            .when((!compact || self.compact_detail) && selected.is_some(), |el| el.child(
                                div().id("company-connectors-selected-scroll").flex_1().min_w_0().min_h_0()
                                    .h_full().overflow_y_scroll().py(px(24.0))
                                    .when(!compact, |el| el.pl(px(28.0)).pr(px(8.0)).border_l_1().border_color(p.border))
                                    .when_some(selected.as_ref(), |el, connector| el.child(self.render_service_detail(connector, cx))),
                            )),
                    )),
            )
    }
}

fn connector_accounts(
    connector: &CompanyConnectorProjection,
    accounts: &[CompanyConnectorAccountProjection],
    p: ConnectorPalette,
    show_permissions: bool,
) -> AnyElement {
    let linked: Vec<_> = accounts
        .iter()
        .filter(|account| account_matches_connector(account, connector))
        .collect();
    let multiple = linked.len() > 1;
    let mut details = div().flex().flex_col().gap(px(16.0)).w_full().min_w_0();
    if linked.is_empty() {
        return details.child(
            div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted)
                .child(if connector.linked_accounts > 0 {
                    "Account details are unavailable. Refresh to check the saved sign-in."
                } else if show_permissions {
                    "The provider will show the requested permissions before you approve sign-in."
                } else {
                    "Sign in to choose which account to use."
                }),
        ).into_any_element();
    }
    for account in linked {
        if show_permissions {
            details = details.child(
                div().flex().flex_col().gap(px(8.0))
                    .when(multiple, |el| el.child(div().text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM).child(account_identity(account).to_owned())))
                    .child(div().text_size(px(12.0)).text_color(p.muted).child("Provider permissions"))
                    .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(p.muted)
                        .child("These are the provider's grants. Company OS account tools currently support read-only access."))
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(p.muted)
                        .child(if account.scopes.is_empty() {
                            "Permissions have not been reported.".to_owned()
                        } else {
                            account.scopes.iter().map(|scope| connector_permission_label(scope))
                                .collect::<Vec<_>>().join(" · ")
                        }))
                    .when_some(account.last_success_at.as_deref(), |el, time| el.child(
                        div().text_size(px(12.0)).text_color(p.muted)
                            .child(format!("Last successful access: {}", checked_time(time)))))
                    .when_some(account.last_failure_at.as_deref(), |el, time| el.child(
                        div().text_size(px(12.0)).text_color(p.muted)
                            .child(format!("Last failed access: {}", checked_time(time)))))
                    .when(connector_account_needs_attention(account), |el| el.child(
                        div().text_size(px(12.0)).line_height(px(18.0)).text_color(p.red)
                            .child("Review this account's sign-in and permissions. Reconnect if authorization has expired."))),
            );
        } else {
            let attention = connector_account_needs_attention(account);
            let connected = account_has_checked_connection(account);
            let label = if connected
                && matches!(
                    connector.key.as_str(),
                    "microsoft_365_mail" | "gmail_business" | "gmail"
                ) {
                "Connected email"
            } else {
                account_sign_in_label(account)
            };
            details = details.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(account_identity(account).to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(if attention {
                                p.red
                            } else if connected {
                                p.green
                            } else {
                                p.muted
                            })
                            .child(label),
                    )
                    .when_some(account.last_success_at.as_deref(), |el, time| {
                        el.child(div().text_size(px(12.0)).text_color(p.muted)
                            .child(format!("Last successful access · {}", checked_time(time))))
                    })
                    .when_some(account.last_failure_at.as_deref().filter(|_| attention), |el, time| {
                        el.child(div().text_size(px(12.0)).text_color(p.red)
                            .child(format!("Last failed access · {}", checked_time(time))))
                    }),
            );
        }
    }
    details.into_any_element()
}

pub(super) fn connector_fact(
    label: &'static str,
    value: &str,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
) -> AnyElement {
    div()
        .min_w_0()
        .child(div().text_size(px(12.0)).text_color(muted).child(label))
        .child(
            div()
                .mt(px(3.0))
                .text_size(px(13.0))
                .text_color(ink)
                .child(value.to_owned()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_refresh_does_not_claim_an_account_when_nothing_was_imported() {
        let notice = executor_sync_notice(
            "Gmail",
            &serde_json::json!({
                "synced": true,
                "sync": { "accountsUpserted": [] },
            }),
        );
        assert!(
            notice.starts_with("No account details were imported for Gmail."),
            "{notice}"
        );
    }

    #[test]
    fn sign_in_import_notice_does_not_contradict_projected_access() {
        let notice = executor_sync_notice(
            "Slack",
            &serde_json::json!({
                "sync": { "accountsUpserted": ["account-1"] },
                "projection": { "accounts": [{
                    "provider": "slack", "connectorKey": "slack",
                    "status": "active", "hasAuthState": true,
                    "lastSuccessAt": "2026-09-07T12:00:00Z"
                }] }
            }),
        );
        assert_eq!(
            notice,
            "Slack setup was refreshed. Account details were imported."
        );
    }

    #[test]
    fn installed_service_stays_selected_while_its_catalog_refreshes() {
        let previous_catalog = vec![service()];
        assert_eq!(
            selected_service_after_refresh(Some("new-service"), &previous_catalog, true).as_deref(),
            Some("new-service"),
            "Clearing search during installation must not redirect setup to an old service"
        );
        let mut added = service();
        added.key = "new-service".into();
        assert_eq!(
            selected_service_after_refresh(Some("new-service"), &[added], false).as_deref(),
            Some("new-service")
        );
        assert_eq!(
            selected_service_after_refresh(Some("removed-service"), &previous_catalog, false)
                .as_deref(),
            Some("gmail_business")
        );
    }

    fn service() -> CompanyConnectorProjection {
        CompanyConnectorProjection {
            key: "gmail_business".into(),
            label: "Gmail Business".into(),
            category: "email".into(),
            provider_key: "gmail".into(),
            auth_mode: "oauth2".into(),
            native_runtime: "executor_mcp".into(),
            executor_namespace: Some("google_gmail".into()),
            notes: String::new(),
            trigger_kinds: Vec::new(),
            configured_connectors: 0,
            linked_accounts: 0,
            catalog_tools: 0,
            native_tool_count: 0,
        }
    }

    fn account() -> CompanyConnectorAccountProjection {
        CompanyConnectorAccountProjection {
            account_id: "account-1".into(),
            provider: "gmail".into(),
            account_ref: "work".into(),
            account_label: None,
            connector_key: Some("gmail_business".into()),
            status: "active".into(),
            scopes: Vec::new(),
            has_auth_state: true,
            token_refresh_status: Some("healthy".into()),
            last_success_at: None,
            last_failure_at: None,
            last_error: None,
        }
    }

    #[gpui::test]
    fn connectors_wait_for_the_engine_before_offering_recovery(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Theme::default());
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| AppState::new());
            ConnectorsPage::new(state, cx)
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("connector-list-loading").is_some());
        assert!(cx.debug_bounds("connector-load-error").is_none());
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("connector-list-loading").is_some());
    }

    #[gpui::test]
    fn company_accounts_precede_unconfigured_email_services(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Theme::default());
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| AppState::new());
            let mut page = ConnectorsPage::new(state, cx);
            page.load_task = None;
            page.loading = false;
            let mut checked = account();
            checked.last_success_at = Some("2026-12-05T10:00:00Z".into());
            let mut available = service();
            available.key = "microsoft_365_mail".into();
            available.provider_key = "microsoft_graph".into();
            page.projection = Some(CompanyConnectorsProjection {
                schema: "test".into(),
                company_id: "demo".into(),
                connectors: vec![available, service()],
                accounts: vec![checked],
                active_sessions: 0,
                active_triggers: 0,
                mcp_gateway_configured: false,
            });
            page
        });
        cx.update(|window, cx| window.draw(cx).clear());
        let checked = cx.debug_bounds("company-connector-gmail_business").unwrap();
        let available = cx
            .debug_bounds("company-connector-microsoft_365_mail")
            .unwrap();
        assert!(checked.top() < available.top());
    }

    #[test]
    fn saved_accounts_and_tool_counts_are_not_checked_connections() {
        let mut service = service();
        let available = connector_readiness(&service, &[], None);
        assert!(ConnectorFilter::Available.matches(available));
        service.configured_connectors = 1;
        service.linked_accounts = 1;
        service.catalog_tools = 20;
        let state = connector_readiness(&service, &[account()], None);
        assert_eq!(
            state.label(),
            "Setup saved",
            "saving credentials must not imply a successful check"
        );
        assert!(ConnectorFilter::SetupSaved.matches(state));
        assert!(!ConnectorFilter::Connected.matches(state));
        assert!(!ConnectorFilter::Available.matches(state));
    }

    #[test]
    fn explicit_account_identity_does_not_connect_a_sibling_service() {
        let service = service();
        let mut account = account();
        account.connector_key = Some("another_gmail_connector".into());
        account.last_success_at = Some("2026-09-07T01:00:00Z".into());
        assert!(!account_matches_connector(&account, &service));
        assert_eq!(
            connector_readiness(&service, &[account.clone()], None),
            ConnectorReadiness::Available
        );
        account.connector_key = None;
        assert!(
            account_matches_connector(&account, &service),
            "legacy accounts retain the provider fallback"
        );
    }

    #[test]
    fn failed_checks_and_revocation_override_an_older_success() {
        let service = service();
        let mut account = account();
        account.last_success_at = Some("2026-09-07T01:00:00Z".into());
        assert_eq!(
            connector_readiness(&service, &[account.clone()], None),
            ConnectorReadiness::Connected
        );
        account.last_failure_at = Some("2026-09-07T01:01:00Z".into());
        let state = connector_readiness(&service, &[account.clone()], None);
        assert!(ConnectorFilter::Attention.matches(state));
        assert!(!ConnectorFilter::Connected.matches(state));
        account.last_success_at = Some("2026-09-07T01:02:00Z".into());
        assert_eq!(
            connector_readiness(&service, &[account.clone()], None),
            ConnectorReadiness::Connected
        );
        account.status = "revoked".into();
        assert_eq!(
            connector_readiness(&service, &[account], None),
            ConnectorReadiness::Attention
        );
    }

    #[test]
    fn custom_servers_need_trust_and_a_dated_connection_result() {
        let service = service();
        let mut entry = serde_json::json!({
            "builtin": false, "trust_state": "trusted", "auth_state": "ready", "connection_state": "disconnected"
        });
        assert_eq!(
            connector_readiness(&service, &[], Some(&entry)),
            ConnectorReadiness::SetupSaved
        );
        entry["connection_state"] = serde_json::json!("connected");
        assert_eq!(
            connector_readiness(&service, &[], Some(&entry)),
            ConnectorReadiness::SetupSaved
        );
        entry["connected_at"] = serde_json::json!("2026-09-07T01:00:00Z");
        assert_eq!(
            connector_readiness(&service, &[], Some(&entry)),
            ConnectorReadiness::Connected
        );
        entry["trust_state"] = serde_json::json!("untrusted");
        assert_eq!(
            connector_readiness(&service, &[], Some(&entry)),
            ConnectorReadiness::SetupSaved
        );
    }

    #[test]
    fn errors_offer_guidance_without_echoing_remote_response_material() {
        let message = connector_error_message(
            "HTTP 403: https://private.example/?token=secret-value authorization: Bearer secret-value",
        );
        assert!(message.contains("administrator"));
        assert!(!message.contains("secret-value"));
        assert!(!message.contains("private.example"));
        assert!(connector_error_message("request timed out").contains("respond in time"));
        assert!(valid_credential_reference("SERVICE_TOKEN"));
        assert!(!valid_credential_reference("Bearer secret-value"));
    }
}
