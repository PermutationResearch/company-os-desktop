import { useCallback, useEffect, useMemo, useState } from "react";
import { ComputerControl } from "./computer-control/status.tsx";
import { AccountConnectors } from "./connectors/accounts.tsx";
import { Button } from "./connectors/ui.tsx";
import { LessonsView } from "./lessons/view.tsx";
import { CompanyOsRpcClient, defaultRpcUrl } from "./rpc/client.ts";
import { TraceExplorerView } from "./traces/view.tsx";
import { WorkspaceExplorer } from "./workspace/view.tsx";
import {
  parseConnectorTemplates,
  parseEngineInfo,
  parseMcpDirectory,
  parseMcpRegistry,
  parseOutcomeRadar,
  rpcMethods,
  type ConnectorTemplate,
  type EngineInfo,
  type McpDirectoryEntry,
  type McpRegistryConnector,
  type OutcomeRadar,
  type PulseOpportunity,
} from "./rpc/protocol.ts";

type RuntimeState =
  | { phase: "connecting" }
  | { phase: "ready"; engine: EngineInfo }
  | { phase: "blocked"; message: string };

const colors = {
  canvas: "#10110f",
  panel: "#171915",
  panelRaised: "#20231d",
  line: "#30352c",
  text: "#f0f2e9",
  muted: "#9ba390",
  accent: "#b6f36b",
  danger: "#ff9b8e",
  warm: "#f3bd72",
};

type Surface = "start" | "lessons" | "radar" | "connectors" | "computer" | "traces" | "workspace";

type RadarState =
  | { phase: "loading" }
  | { phase: "ready"; data: OutcomeRadar }
  | { phase: "blocked"; message: string };

export function CompanyOsApp() {
  const client = useMemo(() => new CompanyOsRpcClient(defaultRpcUrl()), []);
  const [runtime, setRuntime] = useState<RuntimeState>({ phase: "connecting" });
  const [attempt, setAttempt] = useState(0);
  const [surface, setSurface] = useState<Surface>("start");

  const retry = useCallback(() => {
    client.close();
    setRuntime({ phase: "connecting" });
    setAttempt((value) => value + 1);
  }, [client]);

  useEffect(() => {
    let cancelled = false;
    void client
      .call(rpcMethods.engineReady, {}, 15_000)
      .then(() => client.call<unknown>(rpcMethods.engineInfo, {}))
      .then((value) => {
        if (cancelled) return;
        const engine = parseEngineInfo(value);
        console.log("[company-os] runtime ready", {
          workspaceScope: engine.workspaceScope,
          deviceIdPresent: engine.deviceId.length > 0,
        });
        setRuntime({ phase: "ready", engine });
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        const message = error instanceof Error ? error.message : "Company OS runtime is unavailable";
        console.warn("[company-os] runtime blocked", { message });
        setRuntime({ phase: "blocked", message });
      });
    return () => {
      cancelled = true;
    };
  }, [attempt, client]);

  useEffect(() => () => client.close(), [client]);

  return (
    <div style={{ width: "100%", height: "100%", backgroundColor: colors.canvas, display: "flex" }}>
      <div
        style={{
          width: 248,
          height: "100%",
          backgroundColor: colors.panel,
          borderRightWidth: 1,
          borderColor: colors.line,
          padding: 20,
          display: "flex",
          flexDirection: "column",
          gap: 24,
        }}
      >
        <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <text style={{ color: colors.text, fontSize: 18, fontWeight: 650 }}>Company OS</text>
          <text style={{ color: colors.muted, fontSize: 12 }}>Native operating workspace</text>
        </div>
        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          <NavItem label="Start" active={surface === "start"} onClick={() => setSurface("start")} />
          <NavItem label="Lessons" active={surface === "lessons"} onClick={() => setSurface("lessons")} />
          <NavItem label="Outcome Radar" active={surface === "radar"} onClick={() => setSurface("radar")} />
          <NavItem label="Trace explorer" active={surface === "traces"} onClick={() => setSurface("traces")} />
          <NavItem label="Workspace" active={surface === "workspace"} onClick={() => setSurface("workspace")} />
          <NavItem label="Connectors" active={surface === "connectors"} onClick={() => setSurface("connectors")} />
          <NavItem label="Computer control" active={surface === "computer"} onClick={() => setSurface("computer")} />
          <NavItem label="Work" />
          <NavItem label="Runs" />
          <NavItem label="Evidence" />
        </div>
        <div style={{ flexGrow: 1 }} />
        <text style={{ color: colors.muted, fontSize: 11 }}>GPUiX feasibility build</text>
      </div>

      <div style={{ flexGrow: 1, height: "100%", padding: 40, display: "flex", flexDirection: "column", gap: 24, overflowY: "auto" }}>
        {runtime.phase === "connecting" ? <Connecting /> : null}
        {runtime.phase === "blocked" ? <Blocked message={runtime.message} onRetry={retry} /> : null}
        {runtime.phase === "ready" ? <Ready engine={runtime.engine} client={client} surface={surface} onNavigate={setSurface} /> : null}
      </div>
    </div>
  );
}

function NavItem({ label, active = false, onClick }: { label: string; active?: boolean; onClick?: () => void }) {
  return (
    <div
      style={{
        padding: 10,
        borderRadius: 8,
        backgroundColor: active ? colors.panelRaised : "transparent",
        cursor: onClick ? "pointer" : "default",
        hover: onClick ? { backgroundColor: colors.panelRaised } : undefined,
      }}
      onClick={onClick}
    >
      <text style={{ color: active ? colors.text : colors.muted, fontSize: 13 }}>{label}</text>
    </div>
  );
}

function Connecting() {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
      <text style={{ color: colors.text, fontSize: 28, fontWeight: 650 }}>Opening your company</text>
      <text style={{ color: colors.muted, fontSize: 14 }}>Checking the private Company OS runtime on this Mac…</text>
    </div>
  );
}

function Blocked({ message, onRetry }: { message: string; onRetry(): void }) {
  return (
    <div
      style={{
        maxWidth: 620,
        padding: 24,
        borderRadius: 14,
        backgroundColor: colors.panel,
        borderWidth: 1,
        borderColor: colors.line,
        display: "flex",
        flexDirection: "column",
        gap: 14,
      }}
    >
      <text style={{ color: colors.text, fontSize: 22, fontWeight: 650 }}>Company OS needs one moment</text>
      <text style={{ color: colors.muted, fontSize: 14 }}>
        The private runtime on this Mac did not answer. Your company data has not been changed.
      </text>
      <text style={{ color: colors.danger, fontSize: 12 }}>{message}</text>
      <div
        onClick={onRetry}
        style={{
          alignSelf: "flex-start",
          padding: 10,
          paddingLeft: 16,
          paddingRight: 16,
          borderRadius: 8,
          cursor: "pointer",
          backgroundColor: colors.accent,
          hover: { backgroundColor: "#c9ff84" },
        }}
      >
        <text style={{ color: "#17200e", fontSize: 13, fontWeight: 650 }}>Try again</text>
      </div>
    </div>
  );
}

function Ready({ engine, client, surface, onNavigate }: { engine: EngineInfo; client: CompanyOsRpcClient; surface: Surface; onNavigate(surface: Surface): void }) {
  const [radar, setRadar] = useState<RadarState>({ phase: "loading" });
  const [notice, setNotice] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const loadRadar = useCallback(async () => {
    setRadar({ phase: "loading" });
    try {
      const value = await client.call<unknown>(rpcMethods.readCompanyPulse, { limit: 12 });
      setRadar({ phase: "ready", data: parseOutcomeRadar(value) });
    } catch (error: unknown) {
      setRadar({ phase: "blocked", message: error instanceof Error ? error.message : "Outcome Radar is unavailable" });
    }
  }, [client]);

  useEffect(() => {
    if (surface === "radar") void loadRadar();
  }, [loadRadar, surface]);

  const decide = useCallback(
    async (opportunity: PulseOpportunity, decision: "accept" | "dismiss") => {
      if (busyId) return;
      setBusyId(opportunity.id);
      setNotice(decision === "accept" ? "Creating a governed Company OS task…" : "Recording the decision…");
      try {
        await client.call(rpcMethods.decideCompanyPulse, { opportunityId: opportunity.id, decision });
        setNotice(decision === "accept" ? "Task created in Company OS." : "Opportunity dismissed.");
        await loadRadar();
      } catch (error: unknown) {
        setNotice(error instanceof Error ? error.message : "Company OS could not record that decision");
      } finally {
        setBusyId(null);
      }
    },
    [busyId, client, loadRadar],
  );

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 24 }}>
      <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
        <text style={{ color: colors.text, fontSize: 30, fontWeight: 650 }}>
          {surface === "radar" ? "Outcome Radar" : surface === "traces" ? "Trace explorer" : surface === "workspace" ? "Workspace" : surface === "lessons" ? "Lessons" : surface === "connectors" ? "Connectors" : surface === "computer" ? "Computer control" : "Your company is ready"}
        </text>
        <text style={{ color: colors.muted, fontSize: 14 }}>
          {surface === "radar"
            ? "Evidence-backed opportunities ranked by Company OS. Every action stays proposal-only until you choose it."
            : surface === "traces"
              ? "Follow finished agent runs as span sequences, then interrogate fleet-level failure patterns from the same screen."
            : surface === "lessons"
              ? "A simple record of recurring human judgment, kept close to the decisions that created it."
            : surface === "connectors"
              ? "Connect your apps, approve access in your browser, and bring your accounts into Company OS."
            : surface === "computer"
              ? "Check this Mac’s access before asking an agent to work in your apps."
            : surface === "workspace"
              ? "Browse, search, preview, and edit the server-authoritative company workspace without exposing an absolute host path."
            : "The GPUiX shell is connected to the real Company OS engine."}
        </text>
      </div>
      <div style={{ display: surface === "connectors" ? "flex" : "none", flexDirection: "column" }}>
        <ConnectorsView client={client} />
      </div>
      {surface === "computer" ? <ComputerControl client={client} /> : null}
      {surface === "traces" ? <TraceExplorerView client={client} /> : null}
      {surface === "workspace" ? <WorkspaceExplorer client={client} workspaceScope={engine.workspaceScope} /> : null}
      {surface === "lessons" ? <LessonsView client={client} /> : null}
      {surface === "radar" ? (
        <OutcomeRadarView state={radar} busyId={busyId} notice={notice} onDecision={decide} onRetry={loadRadar} />
      ) : surface === "start" ? (
        <Overview engine={engine} onOpenLessons={() => onNavigate("lessons")} />
      ) : null}
    </div>
  );
}

function Overview({ engine, onOpenLessons }: { engine: EngineInfo; onOpenLessons(): void }) {
  return (
    <div style={{ width: 520, display: "flex", flexDirection: "column", gap: 20 }}>
      <div style={{ padding: 20, borderRadius: 14, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
        <Fact label="Workspace" value={engine.workspaceScope} />
        <Fact label="Device" value={engine.deviceId} />
        <Fact label="Transport" value="Typed local RPC" />
        <Fact label="Provider lane" value="Company OS broker" />
      </div>
      <div style={{ display: "flex", flexDirection: "column", alignItems: "flex-start", gap: 8 }}>
        <text style={{ color: colors.text, fontSize: 16, fontWeight: 650 }}>What people change can become useful company memory.</text>
        <text style={{ color: colors.muted, fontSize: 13, maxWidth: 480 }}>Review repeated choices with the original decision evidence—without changing anything automatically.</text>
        <Action label="See possible lessons" onClick={onOpenLessons} />
      </div>
    </div>
  );
}

function ConnectorsView({ client }: { client: CompanyOsRpcClient }) {
  const [advanced, setAdvanced] = useState(false);
  return <div style={{ maxWidth: 1040, display: "flex", flexDirection: "column", gap: 24, paddingBottom: 48 }}>
    <div style={{ display: "flex", gap: 10 }}>
      <Button primary={!advanced} onClick={() => setAdvanced(false)}>Accounts</Button>
      <Button primary={advanced} onClick={() => setAdvanced(true)}>Custom MCP & advanced</Button>
    </div>
    <div style={{ display: advanced ? "none" : "flex", flexDirection: "column" }}><AccountConnectors client={client} /></div>
    {advanced ? <AdvancedConnectorsView client={client} /> : null}
  </div>;
}

function AdvancedConnectorsView({ client }: { client: CompanyOsRpcClient }) {
  const [templates, setTemplates] = useState<ConnectorTemplate[]>([]);
  const [registry, setRegistry] = useState<McpRegistryConnector[]>([]);
  const [directory, setDirectory] = useState<McpDirectoryEntry[]>([]);
  const [directoryQuery, setDirectoryQuery] = useState("");
  const [transport, setTransport] = useState<"http" | "stdio">("http");
  const [connectorKey, setConnectorKey] = useState("");
  const [label, setLabel] = useState("");
  const [location, setLocation] = useState("");
  const [args, setArgs] = useState("");
  const [authMode, setAuthMode] = useState<"none" | "bearer" | "api_key">("none");
  const [credentialRef, setCredentialRef] = useState("");
  const [authHeader, setAuthHeader] = useState("X-API-Key");
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [catalogValue, registryValue] = await Promise.all([
        client.call<unknown>(rpcMethods.readCompanyConnectors, {}),
        client.call<unknown>(rpcMethods.readCompanyMcpRegistry, {}),
      ]);
      setTemplates(parseConnectorTemplates(catalogValue));
      setRegistry(parseMcpRegistry(registryValue));
    } catch (error: unknown) {
      setNotice(error instanceof Error ? error.message : "Connector catalog is unavailable");
    } finally {
      setLoading(false);
    }
  }, [client]);

  useEffect(() => {
    void load();
  }, [load]);

  const run = useCallback(
    async (id: string, pending: string, complete: string, action: () => Promise<unknown>) => {
      if (busyId) return;
      setBusyId(id);
      setNotice(pending);
      try {
        await action();
        setNotice(complete);
        await load();
      } catch (error: unknown) {
        setNotice(error instanceof Error ? error.message : "Connector action failed");
      } finally {
        setBusyId(null);
      }
    },
    [busyId, load],
  );

  const connectExecutor = useCallback(
    async (connector: ConnectorTemplate) => {
      const namespace = connector.executorNamespace;
      if (!namespace || busyId) return;
      setBusyId(`executor:${connector.key}`);
      setNotice(`Opening ${connector.label} authorization in your browser…`);
      try {
        const handoff = asRecord(
          await client.call<unknown>(rpcMethods.getCompanyExecutorConnectUrl, {
            namespace,
            displayName: connector.label,
          }),
          "Executor authorization",
        );
        const connectUrl = requiredText(handoff.connectUrl, "Executor connect URL");
        const baseline = numericValue(handoff.connectionCount);
        Bun.spawn(["open", connectUrl], { stdout: "ignore", stderr: "ignore" });
        setNotice(`Finish ${connector.label} authorization in the browser. Company OS is waiting for the new connection…`);

        let connected = false;
        for (let attempt = 0; attempt < 45; attempt += 1) {
          await delay(2_000);
          const snapshot = asRecord(
            await client.call<unknown>(rpcMethods.readCompanyExecutorConnections, { integration: namespace }),
            "Executor connection status",
          );
          if (numericValue(snapshot.connectionCount) > baseline) {
            connected = true;
            break;
          }
        }
        if (!connected) throw new Error("Authorization was not detected within 90 seconds. You can try Connect again.");
        await client.call(rpcMethods.syncCompanyExecutorConnector, { namespace, syncTools: true });
        setNotice(`${connector.label} is authenticated, connected, and synced into the executable catalog.`);
        await load();
      } catch (error: unknown) {
        setNotice(error instanceof Error ? error.message : "Executor authorization failed");
      } finally {
        setBusyId(null);
      }
    },
    [busyId, client, load],
  );

  const searchDirectory = useCallback(async () => {
    if (busyId) return;
    setBusyId("directory-search");
    setNotice("Searching the managed MCP directory…");
    try {
      const value = await client.call<unknown>(rpcMethods.searchCompanyMcpDirectory, { query: directoryQuery });
      const results = parseMcpDirectory(value);
      setDirectory(results);
      setNotice(results.length ? `Found ${results.length} pinned server${results.length === 1 ? "" : "s"}.` : "No matching MCP servers were found.");
    } catch (error: unknown) {
      setNotice(error instanceof Error ? error.message : "Directory search failed");
    } finally {
      setBusyId(null);
    }
  }, [busyId, client, directoryQuery]);

  const addCustom = useCallback(async () => {
    await run("add-custom", "Installing the connector in an inert state…", "Connector installed. Review its pin, then trust it.", async () => {
      const params: Record<string, unknown> = {
        connectorKey,
        label,
        authMode,
      };
      if (transport === "http") params.endpointUrl = location;
      else {
        params.command = location;
        params.args = args.split(/\s+/).filter((value) => value.length > 0);
      }
      if (authMode !== "none") params.credentialRef = credentialRef;
      if (authMode === "api_key") params.authHeader = authHeader;
      await client.call(rpcMethods.addCompanyConnector, params);
      setConnectorKey("");
      setLabel("");
      setLocation("");
      setArgs("");
      setCredentialRef("");
    });
  }, [args, authHeader, authMode, client, connectorKey, credentialRef, label, location, run, transport]);

  if (loading && templates.length === 0 && registry.length === 0) {
    return <text style={{ color: colors.muted, fontSize: 14 }}>Loading governed connector sources…</text>;
  }

  const executorConnectors = templates.filter((connector) => connector.executorNamespace !== null);
  return (
    <div style={{ maxWidth: 1040, display: "flex", flexDirection: "column", gap: 24, paddingBottom: 48 }}>
      {notice ? <Notice text={notice} /> : null}

      <SectionTitle title="Provider connections" detail="OAuth stays in Executor’s loopback browser flow; only secret-free connection metadata returns." />
      <div style={{ display: "flex", gap: 12, flexWrap: "wrap" }}>
        {executorConnectors.map((connector) => (
          <div key={connector.key} style={{ width: 300, padding: 18, borderRadius: 12, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 10 }}>
            <div style={{ display: "flex", justifyContent: "space-between", gap: 12 }}>
              <text style={{ color: colors.text, fontSize: 17, fontWeight: 650 }}>{connector.label}</text>
              <Status text={`${connector.linkedAccounts} linked`} tone={connector.linkedAccounts > 0 ? "good" : "muted"} />
            </div>
            <text style={{ color: colors.muted, fontSize: 12 }}>{connector.notes || `Authorized through ${connector.executorNamespace}.`}</text>
            <Action label={busyId === `executor:${connector.key}` ? "Waiting for browser…" : connector.linkedAccounts > 0 ? "Connect another" : "Connect"} primary={connector.linkedAccounts === 0} onClick={() => void connectExecutor(connector)} />
          </div>
        ))}
      </div>

      <SectionTitle title="Installed MCP servers" detail="A server cannot spawn or receive network traffic until its exact source digest is trusted." />
      {registry.length === 0 ? <text style={{ color: colors.muted, fontSize: 13 }}>No MCP servers installed yet.</text> : registry.map((connector) => (
        <McpConnectorCard
          key={connector.key}
          connector={connector}
          busyId={busyId}
          onTrust={() => void run(`trust:${connector.key}`, `Trusting ${connector.label}…`, "Pinned source trusted. Authenticate it next.", () => client.call(rpcMethods.trustCompanyMcpConnector, { connectorKey: connector.key, sourceDigest: connector.sourceDigest }))}
          onAuthenticate={() => void run(`auth:${connector.key}`, `Authenticating ${connector.label}…`, "Authentication state updated. Connect it next.", () => client.call(rpcMethods.authenticateCompanyMcpConnector, { connectorKey: connector.key }))}
          onConnect={() => void run(`connect:${connector.key}`, `Negotiating MCP with ${connector.label}…`, "Connected with a compatible MCP protocol revision.", () => client.call(rpcMethods.connectCompanyMcpConnector, { connectorKey: connector.key }))}
          onDiscover={() => void run(`discover:${connector.key}`, `Discovering tools from ${connector.label}…`, "Discovery complete. Tools remain unvetted until promoted.", () => client.call(rpcMethods.discoverCompanyMcpTools, { connectorKey: connector.key }))}
          onTool={(toolName, governanceState) => void run(`${governanceState}:${connector.key}:${toolName}`, `${governanceState === "promoted" ? "Promoting" : "Blocking"} ${toolName}…`, governanceState === "promoted" ? "Tool inserted into the governed executable catalog." : "Tool blocked and removed from the executable catalog.", () => client.call(rpcMethods.promoteCompanyMcpTool, { connectorKey: connector.key, toolName, governanceState, effectClass: "read_only" }))}
        />
      ))}

      <SectionTitle title="MCP directory" detail="Published packages are installed with an exact version and source digest, then remain inert." />
      <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
        <Field value={directoryQuery} placeholder="Search published MCP servers" onChange={setDirectoryQuery} width={420} />
        <Action label={busyId === "directory-search" ? "Searching…" : "Search"} primary onClick={() => void searchDirectory()} />
      </div>
      {directory.map((entry) => (
        <div key={entry.registryName} style={{ padding: 16, borderRadius: 10, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", justifyContent: "space-between", gap: 20 }}>
          <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
            <text style={{ color: colors.text, fontSize: 14, fontWeight: 650 }}>{entry.title}</text>
            <text style={{ color: colors.muted, fontSize: 12 }}>{entry.description}</text>
            <text style={{ color: colors.muted, fontSize: 11 }}>{entry.transport} · {entry.version} · {shortDigest(entry.sourceDigest)}</text>
          </div>
          <Action label={entry.installed ? "Installed" : busyId === `install:${entry.registryName}` ? "Installing…" : "Install inert"} onClick={() => {
            if (entry.installed) return;
            void run(`install:${entry.registryName}`, `Installing ${entry.title}…`, "Server installed inert. Review and trust its pin above.", () => client.call(rpcMethods.installCompanyMcpConnector, { registryName: entry.registryName }));
          }} />
        </div>
      ))}

      <SectionTitle title="Add a custom MCP server" detail="HTTP endpoints are HTTPS-only by default and managed policy blocks loopback, private, and link-local targets." />
      <div style={{ padding: 18, borderRadius: 12, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
        <div style={{ display: "flex", gap: 8 }}>
          <Choice label="Remote HTTPS" selected={transport === "http"} onClick={() => setTransport("http")} />
          <Choice label="Local stdio" selected={transport === "stdio"} onClick={() => setTransport("stdio")} />
        </div>
        <div style={{ display: "flex", gap: 10, flexWrap: "wrap" }}>
          <Field value={connectorKey} placeholder="connector-key" onChange={setConnectorKey} width={240} />
          <Field value={label} placeholder="Display name" onChange={setLabel} width={280} />
        </div>
        <Field value={location} placeholder={transport === "http" ? "https://connector.example.com/mcp" : "/absolute/path/to/server"} onChange={setLocation} width={620} />
        {transport === "stdio" ? <Field value={args} placeholder="Arguments separated by spaces" onChange={setArgs} width={620} /> : null}
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          <text style={{ color: colors.muted, fontSize: 12 }}>Authentication</text>
          <Choice label="None" selected={authMode === "none"} onClick={() => setAuthMode("none")} />
          <Choice label="Bearer env" selected={authMode === "bearer"} onClick={() => setAuthMode("bearer")} />
          <Choice label="API key env" selected={authMode === "api_key"} onClick={() => setAuthMode("api_key")} />
        </div>
        {authMode !== "none" ? (
          <div style={{ display: "flex", gap: 10, flexWrap: "wrap" }}>
            <Field value={credentialRef} placeholder="Environment variable name" onChange={setCredentialRef} width={300} />
            {authMode === "api_key" ? <Field value={authHeader} placeholder="Header name" onChange={setAuthHeader} width={220} /> : null}
          </div>
        ) : null}
        <Action label={busyId === "add-custom" ? "Installing…" : "Install inert"} primary onClick={() => void addCustom()} />
      </div>
    </div>
  );
}

function McpConnectorCard({ connector, busyId, onTrust, onAuthenticate, onConnect, onDiscover, onTool }: {
  connector: McpRegistryConnector;
  busyId: string | null;
  onTrust(): void;
  onAuthenticate(): void;
  onConnect(): void;
  onDiscover(): void;
  onTool(toolName: string, state: "promoted" | "blocked"): void;
}) {
  const authenticated = ["ready", "not_required", "external"].includes(connector.authState);
  return (
    <div style={{ padding: 18, borderRadius: 12, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
      <div style={{ display: "flex", justifyContent: "space-between", gap: 16 }}>
        <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
          <text style={{ color: colors.text, fontSize: 17, fontWeight: 650 }}>{connector.label}</text>
          <text style={{ color: colors.muted, fontSize: 11 }}>{connector.transport} · {connector.sourceVersion ?? "custom source"} · {shortDigest(connector.sourceDigest ?? "")}</text>
        </div>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <Status text={connector.trustState} tone={connector.trustState === "trusted" ? "good" : "warm"} />
          <Status text={connector.authState} tone={authenticated ? "good" : "muted"} />
          <Status text={connector.connectionState} tone={connector.connectionState === "connected" ? "good" : "muted"} />
          {connector.protocolVersion ? <Status text={`MCP ${connector.protocolVersion}`} tone="muted" /> : null}
        </div>
      </div>
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
        {connector.trustState !== "trusted" ? <Action label={busyId === `trust:${connector.key}` ? "Trusting…" : "Trust exact digest"} primary onClick={onTrust} /> : null}
        {connector.trustState === "trusted" && !authenticated ? <Action label={busyId === `auth:${connector.key}` ? "Authenticating…" : "Authenticate"} primary onClick={onAuthenticate} /> : null}
        {connector.trustState === "trusted" && authenticated && connector.connectionState !== "connected" ? <Action label={busyId === `connect:${connector.key}` ? "Negotiating…" : "Connect"} primary onClick={onConnect} /> : null}
        {connector.connectionState === "connected" ? <Action label={busyId === `discover:${connector.key}` ? "Discovering…" : "Discover tools"} onClick={onDiscover} /> : null}
      </div>
      {connector.tools.map((tool) => (
        <div key={tool.toolKey} style={{ paddingTop: 10, borderTopWidth: 1, borderColor: colors.line, display: "flex", justifyContent: "space-between", gap: 16 }}>
          <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
            <text style={{ color: colors.text, fontSize: 13, fontWeight: 650 }}>{tool.displayName}</text>
            <text style={{ color: colors.muted, fontSize: 11 }}>{tool.description || tool.toolName}</text>
          </div>
          <div style={{ display: "flex", gap: 7, alignItems: "center" }}>
            <Status text={tool.governanceState} tone={tool.governanceState === "promoted" ? "good" : tool.governanceState === "blocked" ? "danger" : "warm"} />
            {tool.governanceState !== "promoted" ? <Action label="Promote read-only" onClick={() => onTool(tool.toolName, "promoted")} /> : null}
            {tool.governanceState !== "blocked" ? <Action label="Block" onClick={() => onTool(tool.toolName, "blocked")} /> : null}
          </div>
        </div>
      ))}
    </div>
  );
}

function SectionTitle({ title, detail }: { title: string; detail: string }) {
  return <div style={{ display: "flex", flexDirection: "column", gap: 4, paddingTop: 6 }}><text style={{ color: colors.text, fontSize: 19, fontWeight: 650 }}>{title}</text><text style={{ color: colors.muted, fontSize: 12 }}>{detail}</text></div>;
}

function Notice({ text }: { text: string }) {
  return <div style={{ padding: 12, borderRadius: 9, backgroundColor: colors.panelRaised, borderWidth: 1, borderColor: colors.line }}><text style={{ color: colors.text, fontSize: 12 }}>{text}</text></div>;
}

function Status({ text, tone }: { text: string; tone: "good" | "warm" | "danger" | "muted" }) {
  const color = tone === "good" ? colors.accent : tone === "warm" ? colors.warm : tone === "danger" ? colors.danger : colors.muted;
  return <div style={{ padding: 5, paddingLeft: 8, paddingRight: 8, borderRadius: 99, backgroundColor: colors.panelRaised }}><text style={{ color, fontSize: 10, fontWeight: 650 }}>{text.toUpperCase()}</text></div>;
}

function Choice({ label, selected, onClick }: { label: string; selected: boolean; onClick(): void }) {
  return <div onClick={onClick} style={{ padding: 7, paddingLeft: 10, paddingRight: 10, borderRadius: 7, cursor: "pointer", backgroundColor: selected ? colors.accent : colors.panelRaised }}><text style={{ color: selected ? "#17200e" : colors.muted, fontSize: 11, fontWeight: 650 }}>{label}</text></div>;
}

function Field({ value, placeholder, onChange, width }: { value: string; placeholder: string; onChange(value: string): void; width: number }) {
  return <input value={value} placeholder={placeholder} onChange={(event) => onChange(event.value ?? "")} style={{ width, height: 38, paddingLeft: 12, paddingRight: 12, borderRadius: 8, backgroundColor: colors.panelRaised, borderWidth: 1, borderColor: colors.line, color: colors.text, fontSize: 12 }} />;
}

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object") throw new Error(`${label} returned invalid data`);
  return value as Record<string, unknown>;
}

function requiredText(value: unknown, label: string): string {
  if (typeof value !== "string" || !value.trim()) throw new Error(`${label} is missing`);
  return value;
}

function numericValue(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function shortDigest(digest: string): string {
  return digest.length > 22 ? `${digest.slice(0, 16)}…${digest.slice(-6)}` : digest;
}

function delay(milliseconds: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

function OutcomeRadarView({
  state,
  busyId,
  notice,
  onDecision,
  onRetry,
}: {
  state: RadarState;
  busyId: string | null;
  notice: string | null;
  onDecision(opportunity: PulseOpportunity, decision: "accept" | "dismiss"): void;
  onRetry(): void;
}) {
  if (state.phase === "loading") return <text style={{ color: colors.muted, fontSize: 14 }}>Reading the latest company signals…</text>;
  if (state.phase === "blocked") {
    return (
      <div style={{ maxWidth: 660, padding: 20, borderRadius: 14, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
        <text style={{ color: colors.text, fontSize: 18, fontWeight: 650 }}>Radar is unavailable</text>
        <text style={{ color: colors.danger, fontSize: 12 }}>{state.message}</text>
        <Action label="Try again" onClick={onRetry} />
      </div>
    );
  }
  return (
    <div style={{ maxWidth: 860, display: "flex", flexDirection: "column", gap: 14 }}>
      <div style={{ display: "flex", justifyContent: "space-between", gap: 20 }}>
        <text style={{ color: colors.muted, fontSize: 12 }}>{state.data.summary.count} open proposals · ranked {new Date(state.data.generatedAt).toLocaleString()}</text>
        <text style={{ color: colors.warm, fontSize: 12 }}>{state.data.summary.proposalOnly ? "PROPOSAL-ONLY" : "GOVERNED"}</text>
      </div>
      {state.data.opportunities.length === 0 ? (
        <div style={{ paddingTop: 20 }}><text style={{ color: colors.muted, fontSize: 14 }}>No unresolved opportunities. The company is clear.</text></div>
      ) : (
        state.data.opportunities.map((opportunity) => (
          <RadarRow key={opportunity.id} opportunity={opportunity} busy={busyId === opportunity.id} onDecision={onDecision} />
        ))
      )}
      {notice ? <text style={{ color: colors.muted, fontSize: 12 }}>{notice}</text> : null}
    </div>
  );
}

function RadarRow({ opportunity, busy, onDecision }: { opportunity: PulseOpportunity; busy: boolean; onDecision(opportunity: PulseOpportunity, decision: "accept" | "dismiss"): void }) {
  return (
    <div style={{ padding: 20, borderRadius: 14, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
      <div style={{ display: "flex", justifyContent: "space-between", gap: 20 }}>
        <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
          <text style={{ color: colors.warm, fontSize: 11, fontWeight: 650 }}>{opportunity.kind.replaceAll("_", " ").toUpperCase()}</text>
          <text style={{ color: colors.text, fontSize: 20, fontWeight: 650 }}>{opportunity.title}</text>
          <text style={{ color: colors.muted, fontSize: 14 }}>{opportunity.summary}</text>
        </div>
        <text style={{ color: colors.accent, fontSize: 16, fontWeight: 650 }}>P{opportunity.priority}</text>
      </div>
      <div style={{ display: "flex", gap: 24, flexWrap: "wrap" }}>
        <Metric label="Impact" value={opportunity.rankingFactors.impact} />
        <Metric label="Urgency" value={opportunity.rankingFactors.urgency} />
        <Metric label="Confidence" value={opportunity.rankingFactors.confidence} />
        <Metric label="Effort" value={opportunity.rankingFactors.effort} />
        <Metric label="Risk" value={opportunity.rankingFactors.risk} />
      </div>
      <div style={{ display: "flex", alignItems: "center", gap: 12, flexWrap: "wrap" }}>
        <Action label={busy ? "Working…" : "Start governed task"} primary={!busy} onClick={() => onDecision(opportunity, "accept")} />
        <Action label="Dismiss" onClick={() => onDecision(opportunity, "dismiss")} />
        <text style={{ color: colors.muted, fontSize: 12 }}>Next: {opportunity.nextAction}</text>
      </div>
    </div>
  );
}

function Metric({ label, value }: { label: string; value: number }) {
  return <div style={{ display: "flex", flexDirection: "column", gap: 3 }}><text style={{ color: colors.muted, fontSize: 11 }}>{label}</text><text style={{ color: colors.text, fontSize: 12 }}>{value >= 0.8 ? "High" : value >= 0.55 ? "Medium" : "Low"}</text></div>;
}

function Action({ label, primary = false, onClick }: { label: string; primary?: boolean; onClick(): void }) {
  return <div onClick={onClick} style={{ padding: 10, paddingLeft: 14, paddingRight: 14, borderRadius: 8, cursor: "pointer", backgroundColor: primary ? colors.accent : colors.panelRaised, hover: { backgroundColor: primary ? "#c9ff84" : "#2a2e27" } }}><text style={{ color: primary ? "#17200e" : colors.text, fontSize: 12, fontWeight: 650 }}>{label}</text></div>;
}

function Fact({ label, value }: { label: string; value: string }) {
  return (
    <div style={{ display: "flex", justifyContent: "space-between", gap: 20 }}>
      <text style={{ color: colors.muted, fontSize: 12 }}>{label}</text>
      <text style={{ color: colors.text, fontSize: 12 }}>{value}</text>
    </div>
  );
}
