import type { ConnectorTemplate } from "../rpc/protocol.ts";

export interface ConnectorAccount {
  accountId: string;
  provider: string;
  accountRef: string;
  accountLabel: string | null;
  connectorKey: string | null;
  status: string;
  scopes: string[];
  hasAuthState: boolean;
  tokenRefreshStatus: string | null;
  lastSuccessAt: string | null;
  lastFailureAt: string | null;
  lastError: string | null;
}

interface SetupDetails {
  provider: string | null;
  message: string | null;
  setupEnv: string[];
  setupUrl: string | null;
  connectorKey: string | null;
}

export interface SignInSetup extends SetupDetails {
  status: "ready" | "setup_required" | "unsupported";
}

export interface SignIn extends SetupDetails {
  status: "waiting" | "saving" | "saved" | "cancelled" | "expired" | "error" | "setup_required" | "unsupported";
  sessionId: string | null;
  authorizationUrl: string | null;
  expiresAt: string | null;
  accessVerified: boolean;
  projection: unknown | null;
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error(`Invalid ${label} response`);
  return value as Record<string, unknown>;
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value.trim() : null;
}

function required(value: unknown, label: string): string {
  const parsed = text(value);
  if (!parsed) throw new Error(`Company OS returned no ${label}`);
  return parsed;
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.flatMap((item) => text(item) ? [text(item)!] : []) : [];
}

export function parseConnectorAccounts(value: unknown): ConnectorAccount[] {
  const rows = record(value, "connector catalog").accounts;
  if (!Array.isArray(rows)) throw new Error("Connector catalog is missing accounts");
  return rows.map((value) => {
    const row = record(value, "connector account");
    return {
      accountId: required(row.accountId, "account identity"),
      provider: required(row.provider, "account provider"),
      accountRef: text(row.accountRef) ?? "",
      accountLabel: text(row.accountLabel),
      connectorKey: text(row.connectorKey),
      status: text(row.status) ?? "unknown",
      scopes: strings(row.scopes),
      hasAuthState: row.hasAuthState === true,
      tokenRefreshStatus: text(row.tokenRefreshStatus),
      lastSuccessAt: text(row.lastSuccessAt),
      lastFailureAt: text(row.lastFailureAt),
      lastError: text(row.lastError),
    };
  });
}

function setupDetails(row: Record<string, unknown>): SetupDetails {
  return {
    provider: text(row.provider), message: text(row.message),
    setupEnv: strings(row.setupEnv), setupUrl: text(row.setupUrl),
    connectorKey: text(row.connectorKey),
  };
}

export function parseSignInSetup(value: unknown): SignInSetup {
  const row = record(value, "sign-in readiness");
  if (row.status !== "ready" && row.status !== "setup_required" && row.status !== "unsupported") {
    throw new Error("Company OS returned an unknown sign-in readiness status");
  }
  return { ...setupDetails(row), status: row.status };
}

export function parseSignIn(value: unknown): SignIn {
  const row = record(value, "sign-in");
  const status = row.status;
  if (status !== "waiting" && status !== "saving" && status !== "saved" && status !== "cancelled" && status !== "expired" && status !== "error" && status !== "setup_required" && status !== "unsupported") {
    throw new Error("Company OS returned an unknown sign-in status");
  }
  return {
    ...setupDetails(row), status,
    sessionId: status === "waiting" ? required(row.sessionId, "sign-in session identity") : text(row.sessionId),
    authorizationUrl: status === "waiting" ? required(row.authorizationUrl, "provider approval URL") : text(row.authorizationUrl),
    expiresAt: text(row.expiresAt),
    accessVerified: status === "saved" && row.accessVerified === true,
    projection: row.projection ?? null,
  };
}

export function accountMatchesConnector(account: ConnectorAccount, connector: ConnectorTemplate): boolean {
  const provider = account.provider.toLowerCase() === connector.providerKey.toLowerCase();
  return account.connectorKey
    ? provider && account.connectorKey.toLowerCase() === connector.key.toLowerCase()
    : Boolean(connector.providerKey) && provider;
}

export function accountIdentity(account: ConnectorAccount): string {
  const label = account.accountLabel?.trim();
  const reference = account.accountRef.trim();
  return label || (reference.includes("@") && !/[:/ ]/.test(reference) ? reference : "Saved account");
}

function timestamp(value: string | null): number | null {
  if (!value || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i.test(value)) return null;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

export function accountStatus(account: ConnectorAccount | null | undefined): "connected" | "saved" | "attention" | "available" {
  if (!account) return "available";
  const status = account.status.trim().toLowerCase();
  const success = timestamp(account.lastSuccessAt);
  const failure = timestamp(account.lastFailureAt);
  const currentFailure = account.lastFailureAt !== null && (failure === null || success === null || failure >= success);
  if (account.lastError || currentFailure
    || ["failed", "error", "expired", "revoked", "disabled", "disconnected", "inactive", "needs_reconsent"].includes(status)
    || ["needs_reconsent", "failed", "expired", "revoked"].includes(account.tokenRefreshStatus?.toLowerCase() ?? "")) return "attention";
  if (account.hasAuthState && ["active", "connected", "healthy"].includes(status) && success !== null) return "connected";
  return account.hasAuthState ? "saved" : "available";
}

const names: Record<string, string> = {
  microsoft_365_mail: "Outlook", gmail_business: "Gmail", gmail: "Gmail",
  google_drive: "Google Drive", google_calendar: "Google Calendar", google_sheets: "Google Sheets",
  google_docs: "Google Docs", google_slides: "Google Slides", google_ads: "Google Ads",
  google_analytics: "Google Analytics", youtube: "YouTube", github: "GitHub", slack: "Slack", notion: "Notion", stripe: "Stripe",
};

export function isAccountConnector(connector: ConnectorTemplate, registry?: { builtin?: boolean }): boolean {
  const supported = (connector.key === "microsoft_365_mail" && connector.providerKey === "microsoft_graph")
    || (connector.key === "gmail_business" && connector.providerKey === "gmail")
    || (connector.key === connector.providerKey && connector.key !== "gmail" && Object.hasOwn(names, connector.key));
  return supported && ["oauth", "oauth2", "oauth_2", "authorization_code"].includes(connector.authMode.trim().toLowerCase()) && registry?.builtin !== false;
}

export function connectorName(connector: ConnectorTemplate): string {
  return names[connector.key] ?? connector.label;
}
