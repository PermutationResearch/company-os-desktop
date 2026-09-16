import { describe, expect, it, vi } from "vitest";
import { CompanyOsRpcClient, type WebSocketLike } from "./client.ts";
import {
  parseConnectorTemplates,
  parseEngineInfo,
  parseMcpDirectory,
  parseMcpRegistry,
  parseOutcomeRadar,
} from "./protocol.ts";

class FakeSocket implements WebSocketLike {
  readyState = 0;
  sent: string[] = [];
  listeners = new Map<string, Set<(event: any) => void>>();

  addEventListener(type: string, listener: (event: any) => void) {
    const listeners = this.listeners.get(type) ?? new Set();
    listeners.add(listener);
    this.listeners.set(type, listeners);
  }

  removeEventListener(type: string, listener: (event: any) => void) {
    this.listeners.get(type)?.delete(listener);
  }

  send(data: string) {
    this.sent.push(data);
  }

  close() {
    this.readyState = 3;
    this.emit("close", {});
  }

  open() {
    this.readyState = 1;
    this.emit("open", {});
  }

  receive(frame: unknown) {
    this.emit("message", { data: JSON.stringify(frame) });
  }

  emit(type: string, event: unknown) {
    for (const listener of this.listeners.get(type) ?? []) listener(event);
  }
}

describe("CompanyOsRpcClient", () => {
  it("rejects non-loopback transports", () => {
    expect(() => new CompanyOsRpcClient("wss://example.com/rpc")).toThrow(/loopback/);
  });

  it("speaks the engine unary envelope", async () => {
    const socket = new FakeSocket();
    const client = new CompanyOsRpcClient("ws://127.0.0.1:27654", () => socket);
    const connected = client.connect();
    socket.open();
    await connected;

    const result = client.call("EngineInfo", {});
    await new Promise((resolve) => setTimeout(resolve, 0));
    const request = JSON.parse(socket.sent[0]!);
    expect(request).toEqual({ id: 1, method: "EngineInfo", params: {} });
    socket.receive({ id: request.id, ok: { deviceId: "device-1", workspaceScope: "local" } });

    await expect(result).resolves.toEqual({ deviceId: "device-1", workspaceScope: "local" });
    client.close();
  });

  it("streams items and sends cancellation", async () => {
    const socket = new FakeSocket();
    const client = new CompanyOsRpcClient("ws://localhost:27654", () => socket);
    const connected = client.connect();
    socket.open();
    await connected;
    const onItem = vi.fn();
    const onError = vi.fn();
    const cancel = await client.subscribe("UpdateStatus", {}, onItem, onError);
    const request = JSON.parse(socket.sent[0]!);

    socket.receive({ id: request.id, item: { currentVersion: "0.2.1" } });
    expect(onItem).toHaveBeenCalledWith({ currentVersion: "0.2.1" });
    cancel();
    expect(JSON.parse(socket.sent[1]!)).toEqual({ id: request.id, cancel: true });
    expect(onError).not.toHaveBeenCalled();
    client.close();
  });

  it("fails pending calls when the engine closes", async () => {
    const socket = new FakeSocket();
    const client = new CompanyOsRpcClient("ws://127.0.0.1:27654", () => socket);
    const connected = client.connect();
    socket.open();
    await connected;
    const result = client.call("EngineReady", {});
    await new Promise((resolve) => setTimeout(resolve, 0));
    socket.close();
    await expect(result).rejects.toThrow(/connection closed/);
  });
});

describe("parseEngineInfo", () => {
  it("accepts the Rust camelCase projection", () => {
    expect(parseEngineInfo({ deviceId: "device-1", workspaceScope: "local" })).toEqual({
      deviceId: "device-1",
      workspaceScope: "local",
    });
  });

  it("accepts legacy snake_case without weakening required fields", () => {
    expect(parseEngineInfo({ device_id: "device-2", workspace_scope: "synced" })).toEqual({
      deviceId: "device-2",
      workspaceScope: "synced",
    });
    expect(() => parseEngineInfo({ workspaceScope: "local" })).toThrow(/device id/);
  });
});

describe("parseOutcomeRadar", () => {
  it("accepts the Company OS proposal-only projection", () => {
    expect(
      parseOutcomeRadar({
        schema: "company_os.outcome_radar.v1",
        company_id: "company-1",
        opportunities: [
          {
            id: "quality:check-1",
            kind: "data_quality",
            title: "Review stale customer data",
            summary: "A quality check needs an owner.",
            source: "company_data_quality_checks",
            evidence_refs: ["company_data_quality_check:check-1"],
            owner_persona: "operator",
            priority: 90,
            next_action: "Review the failing check",
            requires_human: true,
            ranking_factors: { impact: 0.9, urgency: 0.8, confidence: 0.95, effort: 0.2, risk: 0.1 },
            created_at: "2026-08-31T12:00:00Z",
          },
        ],
        summary: { count: 1, proposal_only: true, source_families: ["company_data_quality_checks"] },
        generated_at: "2026-08-31T12:01:00Z",
      }),
    ).toMatchObject({ companyId: "company-1", opportunities: [{ title: "Review stale customer data" }] });
  });

  it("rejects a projection from another schema", () => {
    expect(() => parseOutcomeRadar({ schema: "other.v1" })).toThrow(/schema/);
  });
});

describe("connector protocol projections", () => {
  it("keeps Executor OAuth metadata reachable without exposing credentials", () => {
    expect(
      parseConnectorTemplates({
        connectors: [
          {
            key: "gmail_business",
            label: "Gmail",
            category: "communications",
            providerKey: "google",
            authMode: "oauth2",
            nativeRuntime: "executor_mcp",
            executorNamespace: "google_gmail",
            notes: "Browser OAuth",
            linkedAccounts: 1,
            catalogTools: 8,
          },
        ],
      }),
    ).toEqual([
      expect.objectContaining({
        key: "gmail_business",
        executorNamespace: "google_gmail",
        linkedAccounts: 1,
      }),
    ]);
  });

  it("parses the pinned MCP lifecycle and discovered tools", () => {
    const digest = `sha256:${"a".repeat(64)}`;
    expect(
      parseMcpRegistry({
        connectors: [
          {
            key: "linear_mcp",
            label: "Linear MCP",
            transport: "http",
            endpoint_url: "https://mcp.linear.app/mcp",
            source_version: "1.2.3",
            source_digest: digest,
            trust_state: "trusted",
            auth_state: "ready",
            connection_state: "connected",
            protocol_version: "2025-06-18",
            tools: [
              {
                tool_name: "search_issues",
                tool_key: "mcp.linear_mcp.search_issues",
                display_name: "Search issues",
                description: "Search Linear issues",
                governance_state: "promoted",
                effect_class: "read_only",
              },
            ],
          },
        ],
      }),
    ).toEqual([
      expect.objectContaining({
        key: "linear_mcp",
        sourceDigest: digest,
        trustState: "trusted",
        connectionState: "connected",
        protocolVersion: "2025-06-18",
        tools: [expect.objectContaining({ toolName: "search_issues", governanceState: "promoted" })],
      }),
    ]);
  });

  it("parses versioned directory entries as inert install choices", () => {
    const digest = `sha256:${"b".repeat(64)}`;
    expect(
      parseMcpDirectory({
        results: [
          {
            registry_name: "com.linear/mcp",
            connector_key: "linear_mcp",
            title: "Linear",
            description: "Issue tracker",
            version: "2.0.0",
            transport: "http",
            source_digest: digest,
            installed: false,
          },
        ],
      }),
    ).toEqual([expect.objectContaining({ registryName: "com.linear/mcp", version: "2.0.0", installed: false })]);
  });
});
