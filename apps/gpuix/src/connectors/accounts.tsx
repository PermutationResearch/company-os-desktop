import { useCallback, useEffect, useRef, useState } from "react";
import type { CompanyOsRpcClient } from "../rpc/client.ts";
import { parseConnectorTemplates, parseMcpRegistry, rpcMethods, type ConnectorTemplate } from "../rpc/protocol.ts";
import { accountIdentity, accountMatchesConnector, accountStatus, connectorName, isAccountConnector, parseConnectorAccounts, parseSignIn, parseSignInSetup, type ConnectorAccount, type SignIn, type SignInSetup } from "./model.ts";
import { followSignIn, openProviderApproval } from "./sign-in.ts";
import { brandMarks } from "./brands.ts";
import { Button, Copy, palette as p } from "./ui.tsx";

const statusNames = { connected: "Connected", saved: "Sign-in saved", attention: "Needs attention", available: "Connect" };

export function AccountConnectors({ client, openApproval = openProviderApproval }: { client: CompanyOsRpcClient; openApproval?: (url: string) => Promise<void> }) {
  const [templates, setTemplates] = useState<ConnectorTemplate[]>([]);
  const [accounts, setAccounts] = useState<ConnectorAccount[]>([]);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<"all" | "saved">("all");
  const [selected, setSelected] = useState<string | null>(null);
  const [setup, setSetup] = useState<SignInSetup | null>(null);
  const [setupLoading, setSetupLoading] = useState(false);
  const [setupAttempt, setSetupAttempt] = useState(0);
  const [adminDetails, setAdminDetails] = useState(false);
  const [signIn, setSignIn] = useState<SignIn | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const mounted = useRef(true);
  const attempt = useRef<AbortController | null>(null);
  const session = useRef<string | null>(null);

  const load = useCallback(async () => {
    const [value, registryValue] = await Promise.all([
      client.call<unknown>(rpcMethods.readCompanyConnectors, {}),
      client.call<unknown>(rpcMethods.readCompanyMcpRegistry, {}),
    ]);
    const registry = parseMcpRegistry(registryValue);
    const nextTemplates = parseConnectorTemplates(value);
    const nextAccounts = parseConnectorAccounts(value);
    if (mounted.current) { setTemplates(nextTemplates.filter((row) => isAccountConnector(row, registry.find((entry) => entry.key === row.key)))); setAccounts(nextAccounts); }
  }, [client]);

  useEffect(() => {
    mounted.current = true;
    void load().catch((error: Error) => { if (mounted.current) setNotice(error.message); })
      .finally(() => { if (mounted.current) setLoading(false); });
    return () => { mounted.current = false; attempt.current?.abort(); };
  }, [load]);

  useEffect(() => {
    if (!selected) return;
    let current = true;
    setSetup(null); setSetupLoading(true); setAdminDetails(false);
    void client.call<unknown>(rpcMethods.readCompanyConnectorSignInSetup, { connectorKey: selected }, 65_000)
      .then((value) => { if (current) setSetup(parseSignInSetup(value)); })
      .catch((error: Error) => { if (current) setNotice(error.message); })
      .finally(() => { if (current) setSetupLoading(false); });
    return () => { current = false; };
  }, [client, selected, setupAttempt]);

  const refresh = async () => {
    try { setLoading(true); await load(); setNotice(null); }
    catch (error) { setNotice(error instanceof Error ? error.message : "Could not refresh accounts."); }
    finally { setLoading(false); }
  };

  const connect = async (connector: ConnectorTemplate) => {
    if (busyRef.current || setup?.status !== "ready") return;
    busyRef.current = true; setBusy(true); setNotice(null); setSignIn(null);
    const controller = new AbortController(); attempt.current = controller;
    try {
      const initial = parseSignIn(await client.call(rpcMethods.startCompanyConnectorSignIn, { connectorKey: connector.key }, 65_000));
      session.current = initial.sessionId;
      if (!mounted.current) return;
      setSignIn(initial);
      if (initial.status === "waiting") {
        if (!initial.authorizationUrl) throw new Error("Sign-in did not return a provider approval page.");
        await openApproval(initial.authorizationUrl);
      }
      const final = await followSignIn(client, initial, setSignIn, controller.signal);
      if (mounted.current && !controller.signal.aborted && final.status === "saved") {
        await load();
        setNotice("Your sign-in is saved. Company OS will remember this account when you reopen the app.");
      }
    } catch (error) {
      if (mounted.current && !controller.signal.aborted) {
        setNotice(error instanceof Error ? error.message : "Could not finish sign-in. Refresh accounts before retrying.");
        // Completion may have committed before a transport error; recover the saved projection.
        await load().catch(() => {});
      }
    } finally {
      if (attempt.current === controller) {
        busyRef.current = false;
        if (mounted.current) setBusy(false);
      }
    }
  };

  const cancel = async () => {
    const sessionId = session.current;
    const controller = attempt.current;
    if (!sessionId) return;
    try {
      const result = parseSignIn(await client.call(rpcMethods.cancelCompanyConnectorSignIn, { sessionId }, 65_000));
      if (!mounted.current || attempt.current !== controller) return;
      setSignIn(result);
      if (["cancelled", "expired", "error", "saved"].includes(result.status)) {
        controller?.abort(); busyRef.current = false; setBusy(false);
        if (result.status === "saved") await load();
      }
    } catch (error) { setNotice(error instanceof Error ? error.message : "Could not cancel sign-in."); }
  };

  const connector = templates.find((row) => row.key === selected);
  const linked = (row: ConnectorTemplate) => accounts.filter((account) => accountMatchesConnector(account, row));
  const visible = templates.filter((row) => {
    const matches = `${connectorName(row)} ${row.notes} ${linked(row).map(accountIdentity).join(" ")}`.toLowerCase().includes(query.trim().toLowerCase());
    return matches && (filter === "all" || linked(row).length > 0);
  });

  if (connector) {
    const saved = linked(connector);
    const needsAttention = saved.some((account) => accountStatus(account) === "attention");
    return <div style={{ display: "flex", flexDirection: "column", gap: 28 }}>
      <div style={{ display: "flex" }}><Button testId="account-back" disabled={busy} onClick={() => { setSelected(null); setSignIn(null); setNotice(null); }}>← All connectors</Button></div>
      <div style={{ display: "flex", gap: 20, alignItems: "center" }}>
        <Brand connector={connector} large />
        <div style={{ flexGrow: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 8 }}><text style={{ color: p.text, fontSize: 28, fontWeight: 600 }}>{connectorName(connector)}</text><Copy muted>{connector.notes}</Copy></div>
        <Button testId="account-connect" primary disabled={busy || signIn?.status === "waiting" || signIn?.status === "saving" || setupLoading || setup?.status !== "ready"} onClick={() => void connect(connector)}>{busy ? "Waiting for approval…" : setupLoading ? "Checking availability…" : needsAttention ? "Reconnect" : saved.length ? "Add account" : "Connect to Company OS"}</Button>
      </div>
      <Copy>Approve access in your browser. Company OS securely saves your sign-in and refreshes access automatically when the provider allows it. You only need to reconnect if authorization expires or is revoked.</Copy>
      {notice ? <Message text={notice} /> : null}
      {signIn ? <div style={{ display: "flex", flexDirection: "column", gap: 12 }}><Message text={signIn.message || (signIn.status === "waiting" ? "Finish signing in and approve access in your browser. Company OS is waiting for your return." : signIn.status === "saved" ? "Your account is saved." : signIn.status)} />{(signIn.status === "waiting" || signIn.status === "saving") && session.current ? <div style={{ display: "flex" }}><Button onClick={() => void cancel()}>Cancel sign-in</Button></div> : null}</div> : null}
      {!setupLoading && setup?.status !== "ready" ? <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        <Copy>{setup ? "This connector needs to be enabled for your Company OS installation." : "Could not check connector availability."}</Copy>
        <div style={{ display: "flex", gap: 10 }}><Button disabled={busy} onClick={() => setSetupAttempt((value) => value + 1)}>Check again</Button><Button onClick={() => setAdminDetails((value) => !value)}>Administrator details</Button></div>
        {adminDetails && setup ? <div style={{ display: "flex", flexDirection: "column", gap: 8 }}><Copy muted>{setup.message}</Copy>{setup.setupEnv.map((field) => <Copy key={field} muted>{field}</Copy>)}</div> : null}
      </div> : null}
      {saved.length ? <div style={{ display: "flex", flexDirection: "column", gap: 12 }}><Heading>Saved accounts</Heading>{saved.map((account) => <div key={account.accountId} style={{ padding: 20, borderRadius: 14, backgroundColor: p.panel, borderWidth: 1, borderColor: p.line, display: "flex", flexDirection: "column", gap: 10 }}>
        <div style={{ display: "flex", justifyContent: "space-between", gap: 12 }}><Copy>{accountIdentity(account)}</Copy><Copy muted>{statusNames[accountStatus(account)]}</Copy></div>
        {accountStatus(account) === "saved" ? <Copy muted>Sign-in is saved. Access will be checked when you use this account.</Copy> : null}
        {account.lastError ? <Copy muted>{account.lastError}</Copy> : null}
        {account.scopes.length ? <Copy muted>{`Approved permissions: ${account.scopes.join(", ")}`}</Copy> : null}
      </div>)}</div> : null}
      <div style={{ display: "flex", flexDirection: "column", gap: 10 }}><Heading>What Company OS can access</Heading><Copy>{connector.notes}</Copy><Copy muted>{connector.nativeToolCount > 0 ? `${connector.nativeToolCount} built-in read tools become available to your agents after sign-in. Each action uses this account's approved permissions.` : "Additional integration setup is required before your agents can use this account."}</Copy></div>
    </div>;
  }

  return <div style={{ display: "flex", flexDirection: "column", gap: 20 }}>
    <div style={{ display: "flex", gap: 10, alignItems: "center", flexWrap: "wrap" }}>
      <input testId="account-search" value={query} placeholder="Search apps or connected accounts" onChange={(event) => setQuery(event.value ?? "")} style={{ flexGrow: 1, minWidth: 220, height: 44, paddingLeft: 14, borderRadius: 10, color: p.text, backgroundColor: p.raised, fontSize: 14 }} />
      <Button primary={filter === "all"} onClick={() => setFilter("all")}>All apps</Button><Button primary={filter === "saved"} onClick={() => setFilter("saved")}>My accounts</Button><Button disabled={loading} onClick={() => void refresh()}>Refresh</Button>
    </div>
    {notice ? <Message text={notice} /> : null}
    {loading ? <Copy muted>Loading your connectors…</Copy> : null}
    <div style={{ display: "flex", flexWrap: "wrap", gap: 14 }}>
      {visible.map((row) => {
        const saved = linked(row);
        const status = saved.some((account) => accountStatus(account) === "attention") ? "attention" : saved.some((account) => accountStatus(account) === "connected") ? "connected" : saved.some((account) => accountStatus(account) === "saved") ? "saved" : "available";
        return <div key={row.key} testId={`account-card-${row.key}`} tabIndex={0} onClick={() => { setSelected(row.key); setNotice(null); }} onKeyDown={(event) => { if (event.key === "enter" || event.key === "space") { setSelected(row.key); setNotice(null); } }} style={{ width: "48%", minWidth: 300, flexGrow: 1, padding: 22, borderRadius: 20, backgroundColor: p.panel, borderWidth: 1, borderColor: p.line, display: "flex", gap: 18, alignItems: "center", cursor: "pointer", hover: { backgroundColor: p.raised } }}>
          <Brand connector={row} />
          <div style={{ display: "flex", flexDirection: "column", gap: 7, flexGrow: 1, minWidth: 0 }}><text style={{ color: p.text, fontSize: 18, fontWeight: 600 }}>{connectorName(row)}</text><Copy muted>{row.notes}</Copy>{saved.length ? <text style={{ color: status === "attention" ? p.warm : p.muted, fontSize: 12 }}>{`${accountIdentity(saved[0])}${saved.length > 1 ? ` +${saved.length - 1}` : ""} · ${statusNames[status]}`}</text> : null}</div>
          <div style={{ width: 38, height: 38, borderRadius: 10, flexShrink: 0, backgroundColor: p.raised, display: "flex", alignItems: "center", justifyContent: "center" }}><text style={{ color: status === "connected" ? p.accent : status === "attention" ? p.warm : p.text, fontSize: 24 }}>{status === "connected" ? "✓" : status === "attention" ? "!" : status === "saved" ? "•" : "+"}</text></div>
        </div>;
      })}
    </div>
    {!loading && !visible.length ? <Copy muted>{templates.length ? "No apps match this view." : "No account connectors are available from this Company OS server."}</Copy> : null}
  </div>;
}

function Brand({ connector, large = false }: { connector: ConnectorTemplate; large?: boolean }) {
  const svg = brandMarks[connector.key];
  return <div style={{ width: large ? 90 : 64, height: large ? 90 : 64, flexShrink: 0, borderRadius: 14, borderWidth: 1, borderColor: p.line, backgroundColor: p.raised, display: "flex", alignItems: "center", justifyContent: "center" }}>{svg ? <img src={svg} alt={connectorName(connector)} objectFit="contain" style={{ width: large ? 58 : 40, height: large ? 58 : 40 }} /> : <text style={{ color: p.accent, fontSize: large ? 28 : 19, fontWeight: 600 }}>{connectorName(connector).split(" ").map((word) => word[0]).slice(0, 2).join("")}</text>}</div>;
}
function Heading({ children }: { children: string }) { return <text style={{ color: p.text, fontSize: 20, fontWeight: 600 }}>{children}</text>; }
function Message({ text }: { text: string }) { return <div style={{ padding: 16, borderRadius: 12, backgroundColor: p.raised }}><Copy>{text}</Copy></div>; }
