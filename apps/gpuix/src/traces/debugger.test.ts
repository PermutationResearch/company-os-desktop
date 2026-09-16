import { describe, expect, it } from "vitest";

import { investigateTrace } from "./debugger.ts";

const companyId = "11111111-1111-4111-8111-111111111111";
const runId = "22222222-2222-4222-8222-222222222222";
const threadId = "33333333-3333-4333-8333-333333333333";
const traceId = "a".repeat(32);

function traceProjection() {
  return {
    schema: "hsm.company_os.trace_query.v1",
    companyId,
    source: "otel-v1-apm-span-*",
    limit: 100,
    rowCount: 1,
    total: 1,
    truncated: false,
    observedAt: "2026-09-15T12:00:00Z",
    columns: [],
    rows: [{ traceId, "attributes.hsm.run_id": runId }],
  };
}

function evidence(kind: "run_story" | "timeline" | "diff" | "operation_preview") {
  return {
    schema: "hsm.company_os.desktop_run_debug_evidence.v1",
    companyId,
    runId,
    kind,
    historyMutated: false,
    evidence: { schema: `server.${kind}.v1`, scope: { company_id: companyId, run_id: runId } },
  };
}

describe("conversational trace debugger", () => {
  it("queries evidence and continues on the durable AgentChat thread", async () => {
    const calls: Array<{ method: string; params: any }> = [];
    const client = {
      async call<T>(method: string, params: any): Promise<T> {
        calls.push({ method, params });
        if (method === "QueryCompanyTraces") return traceProjection() as T;
        if (method === "ReadCompanyRunStory") return evidence("run_story") as T;
        if (method === "ReadCompanyRunTimeline") return evidence("timeline") as T;
        if (method === "EnqueueCompanyChat") return {
          operation: "enqueue", threadId, inputId: "input-1", idempotentNoop: false,
        } as T;
        if (method === "ObtainCompanyChat") return {
          operation: "obtain", threadId, obtainedInputCount: 1,
          reply: `The tool failed [run:${runId}] [trace:${traceId}]`,
        } as T;
        throw new Error(`unexpected ${method}`);
      },
    };

    const first = await investigateTrace(client, {
      question: "Why did this fail?",
      visibleRows: traceProjection().rows,
      selectedTraceId: traceId,
      idempotencyKey: "trace-debug-first",
    });
    expect(first.threadId).toBe(threadId);
    expect(first.runEvidence.map((item) => item.kind)).toEqual(["run_story", "timeline"]);
    expect(first.citations).toEqual([`[run:${runId}]`, `[trace:${traceId}]`]);
    expect(calls.find((call) => call.method === "EnqueueCompanyChat")?.params.threadId).toBeUndefined();

    calls.length = 0;
    await investigateTrace(client, {
      question: "What should I inspect next?",
      visibleRows: traceProjection().rows,
      selectedTraceId: traceId,
      threadId: first.threadId,
      idempotencyKey: "trace-debug-follow-up",
    });
    expect(calls.find((call) => call.method === "EnqueueCompanyChat")?.params.threadId).toBe(threadId);
  });

  it("pivots into frame diff and recovery preview without executing history", async () => {
    const from = "44444444-4444-4444-8444-444444444444";
    const to = "55555555-5555-4555-8555-555555555555";
    const calls: Array<{ method: string; params: any }> = [];
    const client = {
      async call<T>(method: string, params: any): Promise<T> {
        calls.push({ method, params });
        if (method === "QueryCompanyTraces") return traceProjection() as T;
        if (method === "ReadCompanyRunStory") return evidence("run_story") as T;
        if (method === "ReadCompanyRunTimeline") return evidence("timeline") as T;
        if (method === "ReadCompanyRunDiff") return evidence("diff") as T;
        if (method === "PreviewCompanyRunOperation") return evidence("operation_preview") as T;
        if (method === "EnqueueCompanyChat") return { operation: "enqueue", threadId, inputId: "input-2", idempotentNoop: false } as T;
        if (method === "ObtainCompanyChat") return { operation: "obtain", threadId, obtainedInputCount: 1, reply: "Preview only." } as T;
        throw new Error(`unexpected ${method}`);
      },
    };

    const result = await investigateTrace(client, {
      question: `Compare frames ${from} and ${to}, then preview replay from ${to}`,
      visibleRows: traceProjection().rows,
      selectedTraceId: traceId,
      idempotencyKey: "trace-debug-preview",
    });
    expect(result.runEvidence.map((item) => item.kind)).toEqual([
      "run_story", "timeline", "diff", "operation_preview",
    ]);
    expect(calls).toContainEqual({ method: "ReadCompanyRunDiff", params: { runId, fromFrameId: from, toFrameId: to } });
    expect(calls).toContainEqual({ method: "PreviewCompanyRunOperation", params: { runId, frameId: to, operation: "replay" } });
    expect(calls.some((call) => /execute/i.test(call.method))).toBe(false);
  });

  it("keeps an unsent trace question durable and replays it after reconnect", async () => {
    let records: Array<{ idempotencyKey: string; threadId?: string; content: string }> = [];
    let failNextEnqueue = true;
    let enqueueCount = 0;
    const store = {
      load: () => records,
      save: (next: typeof records) => {
        records = next;
      },
    };
    const client = {
      async call<T>(method: string, params: any): Promise<T> {
        if (method === "QueryCompanyTraces") return traceProjection() as T;
        if (method === "ReadCompanyRunStory") return evidence("run_story") as T;
        if (method === "EnqueueCompanyChat") {
          enqueueCount += 1;
          if (failNextEnqueue) {
            failNextEnqueue = false;
            throw new Error("runtime disconnected");
          }
          return { operation: "enqueue", threadId, inputId: `input-${enqueueCount}`, idempotentNoop: enqueueCount === 2 } as T;
        }
        if (method === "ObtainCompanyChat") {
          return { operation: "obtain", threadId, obtainedInputCount: 1, reply: "Recovered [run:22222222-2222-4222-8222-222222222222]" } as T;
        }
        throw new Error(`unexpected ${method} ${JSON.stringify(params)}`);
      },
    };

    await expect(investigateTrace(client, {
      question: "Why did this fail?",
      visibleRows: traceProjection().rows,
      selectedTraceId: traceId,
      idempotencyKey: "durable-trace-question",
      deliveryStore: store,
    })).rejects.toThrow("runtime disconnected");
    expect(records).toHaveLength(1);

    const recovered = await investigateTrace(client, {
      question: "What should I inspect next?",
      visibleRows: traceProjection().rows,
      selectedTraceId: traceId,
      threadId,
      idempotencyKey: "durable-trace-follow-up",
      deliveryStore: store,
    });
    expect(recovered.answer).toContain("Recovered");
    expect(records).toEqual([]);
    expect(enqueueCount).toBe(3);
  });
});
