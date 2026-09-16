/** Native rendering/interaction fixture. No provider requests or credentials. */
import { createTestRoot } from "@gpuix/react/testing";
import { AccountConnectors } from "./accounts.tsx";
import type { CompanyOsRpcClient } from "../rpc/client.ts";
import { rpcMethods } from "../rpc/protocol.ts";

const connectors = [
  { key: "google_drive", providerKey: "google_drive", label: "Google Drive", notes: "Find files and read exported documents from Google Drive." },
  { key: "gmail_business", providerKey: "gmail", label: "Gmail", notes: "Search and read Gmail messages with your agents." },
  { key: "google_calendar", providerKey: "google_calendar", label: "Google Calendar", notes: "Look up calendars, upcoming events, and meeting details." },
  { key: "microsoft_365_mail", providerKey: "microsoft_graph", label: "Outlook", notes: "Find messages and read your Outlook mailbox with your agents." },
  { key: "notion", providerKey: "notion", label: "Notion", notes: "Read shared pages and their content." },
  { key: "slack", providerKey: "slack", label: "Slack", notes: "Read public channels shared with your company." },
].map((row) => ({ ...row, authMode: "oauth2", nativeToolCount: 2 }));
const accounts = [{ accountId: "fixture-account", provider: "microsoft_graph", connectorKey: "microsoft_365_mail", accountLabel: "alex@example.com", status: "active", hasAuthState: true, scopes: ["Mail.Read"], lastSuccessAt: "2026-09-07T12:00:00Z" }];
let browserOpened = false;
let startCount = 0;
const client = { async call(method: string, params: any) {
  if (method === rpcMethods.readCompanyMcpRegistry) return { connectors: [] };
  if (method === rpcMethods.readCompanyConnectors) return { connectors, accounts };
  if (method === rpcMethods.readCompanyConnectorSignInSetup && params.connectorKey === "gmail_business") return { status: "ready", provider: "google", connectorKey: "gmail_business" };
  if (method === rpcMethods.startCompanyConnectorSignIn) { startCount++; return { status: "waiting", sessionId: "fixture-sign-in", authorizationUrl: "https://accounts.google.com/o/oauth2/v2/auth" }; }
  if (method === rpcMethods.readCompanyConnectorSignIn) {
    accounts.push({ ...accounts[0], accountId: "gmail-fixture", connectorKey: "gmail_business", provider: "gmail", accountLabel: "sam@example.com" });
    return { status: "saved", accessVerified: true };
  }
  if (method === rpcMethods.readCompanyConnectorSignInSetup) return { status: "setup_required", provider: "google", setupEnv: ["HSM_OAUTH_GOOGLE_CLIENT_ID"], message: "Google registration is required for this installation." };
  throw new Error(`Unexpected mutation or RPC: ${method}`);
} } as CompanyOsRpcClient;
let view = createTestRoot({ width: 1040, height: 800 });
const content = () => <div style={{ width: "100%", height: "100%", padding: 32, backgroundColor: "#10110f", overflowY: "auto" }}><AccountConnectors client={client} openApproval={async () => { browserOpened = true; }} /></div>;
const settle = async () => { await new Promise((resolve) => setTimeout(resolve, 50)); view.renderer.flush(); };
try {
  view.render(content());
  await settle();
  if (!view.renderer.findByText("alex@example.com")) throw new Error("Saved account identity did not render");
  const drive = view.renderer.findByTestId("account-card-google_drive");
  if (!drive) throw new Error("Google Drive card did not render");
  const bounds = view.renderer.getElementBounds(drive.id);
  if (!bounds || bounds[2] > 1040) throw new Error("Connector card overflowed the native viewport");
  if (process.argv[2]) view.renderer.captureScreenshot(process.argv[2]);
  view.renderer.nativeSimulateKeystrokes(drive.id, "enter");
  await settle();
  if (!view.renderer.findByText("This connector needs to be enabled")) throw new Error("Provider setup result did not render");
  const connect = view.renderer.findByTestId("account-connect");
  if (!connect || connect.customProps?.tabIndex === 0) throw new Error("Unavailable provider should not enable Connect");
  if (process.argv[2]) view.renderer.captureScreenshot(process.argv[2].replace(".png", "-details.png"));
  const back = view.renderer.findByTestId("account-back");
  if (!back) throw new Error("Missing catalog navigation");
  view.renderer.nativeSimulateKeystrokes(back.id, "enter");
  await settle();
  const gmail = view.renderer.findByTestId("account-card-gmail_business");
  if (!gmail) throw new Error("Missing Gmail card");
  view.renderer.nativeSimulateKeystrokes(gmail.id, "enter");
  await settle();
  const approve = view.renderer.findByTestId("account-connect");
  if (!approve) throw new Error("Missing Connect action");
  view.renderer.nativeSimulateKeystrokes(approve.id, "enter");
  for (let tick = 0; tick < 100 && !view.renderer.findByText("sam@example.com"); tick++) await settle();
  if (!browserOpened || !view.renderer.findByText("sam@example.com")) throw new Error("Provider handoff did not complete and refresh the saved account");
  view.unmount();
  view = createTestRoot({ width: 1040, height: 800 });
  view.render(content());
  await settle();
  if (!view.renderer.findByText("sam@example.com") || startCount !== 1) throw new Error("Reopening the view lost the account or restarted OAuth");
  console.log(JSON.stringify({ ok: true, consentFixture: true, reopenRemembered: true, native: view.renderer.hasNative, catalog: true, savedAccount: true, keyboardDetails: true, unavailableProvider: true, cardBounds: bounds }));
} finally { view.unmount(); }
