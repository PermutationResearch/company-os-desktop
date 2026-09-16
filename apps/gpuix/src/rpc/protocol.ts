export const rpcMethods = {
  getCompanyDesktopControlStatus: "GetCompanyDesktopControlStatus",
  engineInfo: "EngineInfo",
  engineReady: "EngineReady",
  readCompanyHome: "ReadCompanyHome",
  readCompanyPulse: "ReadCompanyPulse",
  queryCompanyTraces: "QueryCompanyTraces",
  watchCompanyTraces: "WatchCompanyTraces",
  readCompanyRunStory: "ReadCompanyRunStory",
  readCompanyRunTimeline: "ReadCompanyRunTimeline",
  readCompanyRunDiff: "ReadCompanyRunDiff",
  previewCompanyRunOperation: "PreviewCompanyRunOperation",
  readCompanyRecurringOverrides: "ReadCompanyRecurringOverrides",
  enqueueCompanyChat: "EnqueueCompanyChat",
  obtainCompanyChat: "ObtainCompanyChat",
  retryDelivery: "RetryDelivery",
  listWorkspaceFiles: "ListWorkspaceFiles",
  readWorkspaceFile: "ReadWorkspaceFile",
  writeWorkspaceFile: "WriteWorkspaceFile",
  decideCompanyPulse: "DecideCompanyPulse",
  readCompanyConnectors: "ReadCompanyConnectors",
  readCompanyConnectorSignInSetup: "ReadCompanyConnectorSignInSetup",
  startCompanyConnectorSignIn: "StartCompanyConnectorSignIn",
  readCompanyConnectorSignIn: "ReadCompanyConnectorSignIn",
  cancelCompanyConnectorSignIn: "CancelCompanyConnectorSignIn",
  readCompanyMcpRegistry: "ReadCompanyMcpRegistry",
  searchCompanyMcpDirectory: "SearchCompanyMcpDirectory",
  installCompanyMcpConnector: "InstallCompanyMcpConnector",
  addCompanyConnector: "AddCompanyConnector",
  trustCompanyMcpConnector: "TrustCompanyMcpConnector",
  authenticateCompanyMcpConnector: "AuthenticateCompanyMcpConnector",
  connectCompanyMcpConnector: "ConnectCompanyMcpConnector",
  discoverCompanyMcpTools: "DiscoverCompanyMcpTools",
  promoteCompanyMcpTool: "PromoteCompanyMcpTool",
  getCompanyExecutorConnectUrl: "GetCompanyExecutorConnectUrl",
  readCompanyExecutorConnections: "ReadCompanyExecutorConnections",
  syncCompanyExecutorConnector: "SyncCompanyExecutorConnector",
  updateStatus: "UpdateStatus",
} as const;

export type RpcMethod = (typeof rpcMethods)[keyof typeof rpcMethods] | (string & {});

export interface EnqueueCompanyChatParams {
  /** Company OS thread UUID; omit for the first enqueue. */
  threadId?: string;
  inputKind?: "user" | "tool" | "webhook" | "timer" | "context";
  content: string;
  idempotencyKey: string;
}

export interface ObtainCompanyChatParams {
  threadId: string;
}

export interface EnqueueCompanyChatResult {
  operation: "enqueue";
  threadId: string;
  inputId: string;
  idempotentNoop: boolean;
}

export interface ObtainCompanyChatResult {
  operation: "obtain";
  threadId: string;
  obtainedInputCount: number;
  reply: string;
}

export interface RunEvidenceParams {
  runId: string;
}

export interface RunDiffParams extends RunEvidenceParams {
  fromFrameId: string;
  toFrameId: string;
}

export interface RunOperationPreviewParams extends RunEvidenceParams {
  frameId: string;
  operation: "rewind" | "fork" | "replay";
}

export interface ClientFrame {
  id: number;
  method?: string;
  params?: unknown;
  cancel?: boolean;
}

export interface ServerFrame {
  id: number;
  ok?: unknown;
  err?: string;
  item?: unknown;
  done?: boolean;
}

export interface EngineInfo {
  deviceId: string;
  workspaceScope: "local" | "synced" | "development" | string;
}

export interface PulseRankingFactors {
  impact: number;
  urgency: number;
  confidence: number;
  effort: number;
  risk: number;
}

export interface PulseOpportunity {
  id: string;
  kind: string;
  title: string;
  summary: string;
  source: string;
  evidenceRefs: string[];
  ownerPersona: string | null;
  priority: number;
  nextAction: string;
  requiresHuman: boolean;
  rankingFactors: PulseRankingFactors;
  createdAt: string;
}

export interface OutcomeRadar {
  schema: "company_os.outcome_radar.v1";
  companyId: string;
  opportunities: PulseOpportunity[];
  summary: {
    count: number;
    proposalOnly: boolean;
    sourceFamilies: string[];
  };
  generatedAt: string;
}

/** Evidence-only projection used by the native Lessons surface. */
export interface RecurringOverrideOccurrence {
  episodeId: string;
  question: string;
  openedAt: string;
  reason: string;
  hasMatureOutcomeEvidence: boolean;
}

export interface RecurringOverridePattern {
  id: string;
  decisionKey: string;
  recommendedOption: string;
  selectedOption: string;
  count: number;
  matureOutcomeEpisodeCount: number;
  occurrences: RecurringOverrideOccurrence[];
}

export interface RecurringOverrides {
  schema: "company-os.recurring-overrides.v1";
  companyId: string;
  patterns: RecurringOverridePattern[];
}

export interface ConnectorTemplate {
  key: string;
  label: string;
  category: string;
  providerKey: string;
  authMode: string;
  nativeRuntime: string;
  executorNamespace: string | null;
  notes: string;
  linkedAccounts: number;
  catalogTools: number;
  nativeToolCount: number;
}

export interface McpTool {
  toolName: string;
  toolKey: string;
  displayName: string;
  description: string;
  governanceState: "unvetted" | "promoted" | "blocked";
  effectClass: "propose_only" | "read_only" | "effectful";
}

export interface McpRegistryConnector {
  builtin?: boolean;
  key: string;
  label: string;
  transport: "http" | "stdio";
  endpointUrl: string | null;
  command: string | null;
  sourceVersion: string | null;
  sourceDigest: string | null;
  trustState: "untrusted" | "trusted" | "revoked";
  authState: string;
  connectionState: string;
  protocolVersion: string | null;
  tools: McpTool[];
}

export interface McpDirectoryEntry {
  registryName: string;
  connectorKey: string;
  title: string;
  description: string;
  version: string;
  transport: "http" | "stdio";
  sourceDigest: string;
  installed: boolean;
}

export function isServerFrame(value: unknown): value is ServerFrame {
  if (!value || typeof value !== "object") return false;
  const frame = value as Record<string, unknown>;
  return typeof frame.id === "number" && Number.isSafeInteger(frame.id) && frame.id > 0;
}

export function parseEngineInfo(value: unknown): EngineInfo {
  if (!value || typeof value !== "object") throw new Error("engine returned invalid identity");
  const record = value as Record<string, unknown>;
  const deviceId = record.deviceId ?? record.device_id;
  const workspaceScope = record.workspaceScope ?? record.workspace_scope;
  if (typeof deviceId !== "string" || !deviceId.trim()) {
    throw new Error("engine identity is missing its device id");
  }
  if (typeof workspaceScope !== "string" || !workspaceScope.trim()) {
    throw new Error("engine identity is missing its workspace mode");
  }
  return { deviceId, workspaceScope };
}

function objectRecord(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object") throw new Error(`${label} is invalid`);
  return value as Record<string, unknown>;
}

function either(record: Record<string, unknown>, snake: string, camel: string): unknown {
  return record[snake] ?? record[camel];
}

function optionalString(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value : null;
}

export function parseConnectorTemplates(value: unknown): ConnectorTemplate[] {
  const record = objectRecord(value, "connector catalog");
  const rows = record.connectors;
  if (!Array.isArray(rows)) throw new Error("connector catalog is missing connectors");
  return rows.map((item) => {
    const row = objectRecord(item, "connector");
    return {
      key: requiredString(row, "key", "connector key"),
      label: requiredString(row, "label", "connector label"),
      category: optionalString(row.category) ?? "other",
      providerKey: optionalString(either(row, "provider_key", "providerKey")) ?? "",
      authMode: optionalString(either(row, "auth_mode", "authMode")) ?? "none",
      nativeRuntime: optionalString(either(row, "native_runtime", "nativeRuntime")) ?? "",
      executorNamespace: optionalString(either(row, "executor_namespace", "executorNamespace")),
      notes: optionalString(row.notes) ?? "",
      linkedAccounts: Number(either(row, "linked_accounts", "linkedAccounts") ?? 0),
      catalogTools: Number(either(row, "catalog_tools", "catalogTools") ?? 0),
      nativeToolCount: Number(either(row, "native_tool_count", "nativeToolCount") ?? 0),
    };
  });
}

export function parseMcpRegistry(value: unknown): McpRegistryConnector[] {
  const record = objectRecord(value, "MCP registry");
  if (!Array.isArray(record.connectors)) throw new Error("MCP registry is missing connectors");
  return record.connectors
    .map((item) => {
      const row = objectRecord(item, "MCP connector");
      const tools = Array.isArray(row.tools) ? row.tools : [];
      return {
        key: requiredString(row, "key", "MCP connector key"),
        builtin: typeof row.builtin === "boolean" ? row.builtin : undefined,
        label: requiredString(row, "label", "MCP connector label"),
        transport: row.transport === "stdio" ? "stdio" : "http",
        endpointUrl: optionalString(either(row, "endpoint_url", "endpointUrl")),
        command: optionalString(row.command),
        sourceVersion: optionalString(either(row, "source_version", "sourceVersion")),
        sourceDigest: optionalString(either(row, "source_digest", "sourceDigest")),
        trustState: row.trust_state === "trusted" ? "trusted" : row.trust_state === "revoked" ? "revoked" : "untrusted",
        authState: optionalString(either(row, "auth_state", "authState")) ?? "pending",
        connectionState: optionalString(either(row, "connection_state", "connectionState")) ?? "installed",
        protocolVersion: optionalString(either(row, "protocol_version", "protocolVersion")),
        tools: tools.map((tool) => {
          const parsed = objectRecord(tool, "MCP tool");
          const governance = either(parsed, "governance_state", "governanceState");
          const effect = either(parsed, "effect_class", "effectClass");
          return {
            toolName: requiredString(parsed, "tool_name", "tool name"),
            toolKey: requiredString(parsed, "tool_key", "tool key"),
            displayName: optionalString(either(parsed, "display_name", "displayName")) ?? requiredString(parsed, "tool_name", "tool name"),
            description: optionalString(parsed.description) ?? "",
            governanceState: governance === "promoted" ? "promoted" : governance === "blocked" ? "blocked" : "unvetted",
            effectClass: effect === "read_only" ? "read_only" : effect === "effectful" ? "effectful" : "propose_only",
          } satisfies McpTool;
        }),
      } satisfies McpRegistryConnector;
    })
    .filter((connector) => connector.sourceDigest !== null);
}

export function parseMcpDirectory(value: unknown): McpDirectoryEntry[] {
  const record = objectRecord(value, "MCP directory");
  if (!Array.isArray(record.results)) throw new Error("MCP directory is missing results");
  return record.results.map((item) => {
    const row = objectRecord(item, "MCP directory entry");
    return {
      registryName: requiredString(row, "registry_name", "registry name"),
      connectorKey: requiredString(row, "connector_key", "connector key"),
      title: requiredString(row, "title", "directory title"),
      description: optionalString(row.description) ?? "",
      version: requiredString(row, "version", "source version"),
      transport: row.transport === "stdio" ? "stdio" : "http",
      sourceDigest: requiredString(row, "source_digest", "source digest"),
      installed: row.installed === true,
    };
  });
}

function requiredString(record: Record<string, unknown>, key: string, label: string): string {
  const value = record[key];
  if (typeof value !== "string" || !value.trim()) throw new Error(`radar is missing ${label}`);
  return value;
}

function requiredNumber(record: Record<string, unknown>, key: string, label: string): number {
  const value = record[key];
  if (typeof value !== "number" || !Number.isFinite(value)) throw new Error(`radar has invalid ${label}`);
  return value;
}

export function parseOutcomeRadar(value: unknown): OutcomeRadar {
  if (!value || typeof value !== "object") throw new Error("Company OS returned invalid Outcome Radar");
  const record = value as Record<string, unknown>;
  if (record.schema !== "company_os.outcome_radar.v1") throw new Error("unsupported Outcome Radar schema");
  const opportunities = record.opportunities;
  if (!Array.isArray(opportunities)) throw new Error("radar opportunities are missing");
  const parsed = opportunities.map((item) => {
    if (!item || typeof item !== "object") throw new Error("radar contains an invalid opportunity");
    const row = item as Record<string, unknown>;
    const factors = row.ranking_factors;
    if (!factors || typeof factors !== "object") throw new Error("radar opportunity factors are missing");
    const factorRow = factors as Record<string, unknown>;
    const refs = row.evidence_refs;
    if (!Array.isArray(refs) || !refs.every((ref) => typeof ref === "string")) {
      throw new Error("radar opportunity evidence references are invalid");
    }
    return {
      id: requiredString(row, "id", "opportunity id"),
      kind: requiredString(row, "kind", "opportunity kind"),
      title: requiredString(row, "title", "opportunity title"),
      summary: requiredString(row, "summary", "opportunity summary"),
      source: requiredString(row, "source", "opportunity source"),
      evidenceRefs: refs as string[],
      ownerPersona: typeof row.owner_persona === "string" ? row.owner_persona : null,
      priority: requiredNumber(row, "priority", "priority"),
      nextAction: requiredString(row, "next_action", "next action"),
      requiresHuman: row.requires_human === true,
      rankingFactors: {
        impact: requiredNumber(factorRow, "impact", "impact"),
        urgency: requiredNumber(factorRow, "urgency", "urgency"),
        confidence: requiredNumber(factorRow, "confidence", "confidence"),
        effort: requiredNumber(factorRow, "effort", "effort"),
        risk: requiredNumber(factorRow, "risk", "risk"),
      },
      createdAt: requiredString(row, "created_at", "created at"),
    } satisfies PulseOpportunity;
  });
  const summary = record.summary;
  if (!summary || typeof summary !== "object") throw new Error("radar summary is missing");
  const summaryRow = summary as Record<string, unknown>;
  const sourceFamilies = summaryRow.source_families;
  if (!Array.isArray(sourceFamilies) || !sourceFamilies.every((source) => typeof source === "string")) {
    throw new Error("radar source families are invalid");
  }
  return {
    schema: "company_os.outcome_radar.v1",
    companyId: requiredString(record, "company_id", "company id"),
    opportunities: parsed,
    summary: {
      count: requiredNumber(summaryRow, "count", "summary count"),
      proposalOnly: summaryRow.proposal_only === true,
      sourceFamilies: sourceFamilies as string[],
    },
    generatedAt: requiredString(record, "generated_at", "generated at"),
  };
}

export function parseRecurringOverrides(value: unknown): RecurringOverrides {
  const record = objectRecord(value, "recurring overrides");
  if (record.schema !== "company-os.recurring-overrides.v1") {
    throw new Error("unsupported recurring overrides schema");
  }
  if (!Array.isArray(record.patterns)) throw new Error("recurring overrides are missing patterns");
  const patterns = record.patterns.map((item) => {
    const row = objectRecord(item, "recurring override pattern");
    const occurrences = row.occurrences;
    if (!Array.isArray(occurrences)) throw new Error("recurring override is missing evidence");
    const parsedOccurrences = occurrences.map((occurrence) => {
      const evidence = objectRecord(occurrence, "recurring override evidence");
      if (typeof evidence.hasMatureOutcomeEvidence !== "boolean") {
        throw new Error("recurring override has invalid outcome evidence");
      }
      return {
        episodeId: requiredString(evidence, "episodeId", "episode id"),
        question: requiredString(evidence, "question", "question"),
        openedAt: requiredString(evidence, "openedAt", "opened at"),
        reason: requiredString(evidence, "reason", "reason"),
        hasMatureOutcomeEvidence: evidence.hasMatureOutcomeEvidence,
      } satisfies RecurringOverrideOccurrence;
    });
    const count = requiredNumber(row, "count", "decision count");
    const matureOutcomeEpisodeCount = requiredNumber(row, "matureOutcomeEpisodeCount", "mature outcome count");
    if (!Number.isInteger(count) || count < 2 || count !== parsedOccurrences.length) {
      throw new Error("recurring override has inconsistent decision evidence");
    }
    const matureCount = parsedOccurrences.filter((item) => item.hasMatureOutcomeEvidence).length;
    if (!Number.isInteger(matureOutcomeEpisodeCount) || matureOutcomeEpisodeCount !== matureCount) {
      throw new Error("recurring override has inconsistent outcome evidence");
    }
    return {
      id: requiredString(row, "id", "pattern id"),
      decisionKey: requiredString(row, "decisionKey", "decision key"),
      recommendedOption: requiredString(row, "recommendedOption", "recommended option"),
      selectedOption: requiredString(row, "selectedOption", "selected option"),
      count,
      matureOutcomeEpisodeCount,
      occurrences: parsedOccurrences,
    } satisfies RecurringOverridePattern;
  });
  return {
    schema: "company-os.recurring-overrides.v1",
    companyId: requiredString(record, "companyId", "company id"),
    patterns,
  };
}
