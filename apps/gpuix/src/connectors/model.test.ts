import { describe, expect, it } from "vitest";
import { parseConnectorTemplates } from "../rpc/protocol.ts";
import { accountIdentity, accountMatchesConnector, accountStatus, connectorName, isAccountConnector, parseConnectorAccounts, parseSignIn, parseSignInSetup } from "./model.ts";

const service = () => parseConnectorTemplates({ connectors: [{ key: "google_drive", label: "Drive account", providerKey: "google_drive", authMode: "oauth2", nativeToolCount: 12 }] })[0]!;
const account = (extra = {}) => parseConnectorAccounts({ accounts: [{ accountId: "account-1", provider: "google_drive", accountRef: "work", connectorKey: "google_drive", status: "active", hasAuthState: true, ...extra }] })[0]!;

describe("connector account identity and readiness", () => {
  it("keeps explicit connector identity and provider bound while preserving legacy provider matching", () => {
    expect(accountMatchesConnector(account(), service())).toBe(true);
    expect(accountMatchesConnector(account({ connectorKey: "google_sheets" }), service())).toBe(false);
    expect(accountMatchesConnector(account({ provider: "gmail" }), service())).toBe(false);
    expect(accountMatchesConnector(account({ connectorKey: null }), service())).toBe(true);
    expect(accountIdentity(account({ accountLabel: "alice@example.com" }))).toBe("alice@example.com");
    expect(accountIdentity(account())).toBe("Saved account");
    expect(accountIdentity(account({ accountRef: "oauth:google_drive:subject-123" }))).toBe("Saved account");
    expect(accountIdentity(account({ accountRef: "alice@example.com" }))).toBe("alice@example.com");
  });

  it("requires checked access and keeps saved credentials distinct from verified access", () => {
    expect(accountStatus(null)).toBe("available");
    expect(accountStatus(account())).toBe("saved");
    expect(accountStatus(account({ lastSuccessAt: "2026-09-07T01:00:00Z" }))).toBe("connected");
    expect(accountStatus(account({ lastSuccessAt: "not a timestamp" }))).toBe("saved");
    expect(accountStatus(account({ lastSuccessAt: "2026-09-07T01:00:00Z", hasAuthState: false }))).toBe("available");
  });

  it("lets reconsent and current failure override earlier successful access", () => {
    const checked = { lastSuccessAt: "2026-09-07T01:00:00Z" };
    expect(accountStatus(account({ ...checked, tokenRefreshStatus: "needs_reconsent" }))).toBe("attention");
    expect(accountStatus(account({ ...checked, lastFailureAt: "2026-09-07T02:00:00Z" }))).toBe("attention");
    expect(accountStatus(account({ ...checked, lastFailureAt: "2026-09-07T00:00:00Z" }))).toBe("connected");
    expect(accountStatus(account({ ...checked, lastError: "Access revoked" }))).toBe("attention");
  });

  it("recognizes supported OAuth accounts without misclassifying custom MCP packages", () => {
    expect(isAccountConnector(service())).toBe(true);
    expect(isAccountConnector(service(), { builtin: false })).toBe(false);
    expect(isAccountConnector({ ...service(), key: "community_drive" })).toBe(false);
    expect(connectorName(service())).toBe("Google Drive");
    expect(service().nativeToolCount).toBe(12);
  });
});

describe("direct sign-in responses", () => {
  it("accepts readiness without starting a session and preserves setup requirements", () => {
    expect(parseSignInSetup({ status: "ready", connectorKey: "google_drive" }).status).toBe("ready");
    expect(parseSignInSetup({ status: "setup_required", setupEnv: ["HSM_OAUTH_GOOGLE_CLIENT_ID"] }).setupEnv).toEqual(["HSM_OAUTH_GOOGLE_CLIENT_ID"]);
  });

  it("requires session identity and an approval URL for waiting and exact saved verification", () => {
    const waiting = { status: "waiting", sessionId: "session-1", authorizationUrl: "https://accounts.google.com/o/oauth2/v2/auth" };
    expect(parseSignIn(waiting).sessionId).toBe("session-1");
    expect(() => parseSignIn({ status: "waiting" })).toThrow();
    expect(parseSignIn({ status: "saved", accessVerified: true }).accessVerified).toBe(true);
    expect(parseSignIn({ status: "saved", accessVerified: "true" }).accessVerified).toBe(false);
    expect(() => parseSignIn({ status: "success" })).toThrow();
    expect(() => parseSignInSetup({ status: "connected" })).toThrow();
  });

  it("projects only public identity fields and never retains supplied credentials", () => {
    const parsed = account({ accessToken: "secret", authState: { token: "secret" } });
    expect(JSON.stringify(parsed)).not.toContain("secret");
    expect(() => parseConnectorAccounts({ accounts: [{}] })).toThrow();
  });
});
