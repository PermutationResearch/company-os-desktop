import { describe, expect, it } from "vitest";

import {
  buildTraceDebugPrompt,
  debugIntentForQuestion,
  durationLabel,
  extractTraceDebugCitations,
  liveTraceRows,
  MAX_TRACE_DEBUG_PROMPT_CHARS,
  parseRunDebugEvidence,
  parseTraceQueryResult,
  parseTraceStreamEvent,
  reduceTraceStreamEvent,
  traceSelectionFromRows,
  traceResourceSummary,
  traceSpansStatement,
  traceStatementForQuestion,
} from "./model.ts";

describe("native trace explorer model", () => {
  it("accepts the bounded Company OS trace projection", () => {
    const result = parseTraceQueryResult({
      schema: "hsm.company_os.trace_query.v1",
      companyId: "11111111-1111-4111-8111-111111111111",
      source: "otel-v1-apm-span-*",
      limit: 100,
      rowCount: 1,
      total: 1,
      truncated: false,
      observedAt: "2026-09-15T12:00:00Z",
      columns: [{ name: "traceId", type: "string" }],
      rows: [{ traceId: "a".repeat(32), "attributes.hsm.run_status": "success" }],
    });

    expect(result.rows).toHaveLength(1);
    expect(result.columns).toEqual([{ name: "traceId", type: "string" }]);
    expect(result.companyId).toBe("11111111-1111-4111-8111-111111111111");
  });

  it("refuses unversioned or unbounded projections", () => {
    expect(() => parseTraceQueryResult({ rows: [] })).toThrow(/schema/);
    expect(() => parseTraceQueryResult({
      schema: "hsm.company_os.trace_query.v1",
      companyId: "company-1",
      source: "otel-v1-apm-span-*",
      limit: 201,
      rowCount: 0,
      truncated: false,
      observedAt: "2026-09-15T12:00:00Z",
      columns: [],
      rows: [],
    })).toThrow(/limit/);
  });

  it("compiles operator questions into the read-only trace source", () => {
    expect(traceStatementForQuestion("Which traces called a model but no tool?"))
      .toContain("stats count(eval(");
    expect(traceStatementForQuestion("Show quality verdicts"))
      .toContain("attributes.eval.verdict");
    expect(traceStatementForQuestion("Show failed runs"))
      .toContain("attributes.hsm.run_status` = 'error'");
    expect(traceStatementForQuestion("source=otel-v1-apm-span-* | head 3"))
      .toBe("source=otel-v1-apm-span-* | head 3");
  });

  it("builds a span drill-down only for a real trace id", () => {
    expect(traceSpansStatement("a".repeat(32))).toContain("where traceId =");
    expect(() => traceSpansStatement("not-a-trace")).toThrow(/32 hexadecimal/);
  });

  it("formats trace duration without disguising long-running failures", () => {
    expect(durationLabel(450_000_000)).toBe("450 ms");
    expect(durationLabel(90_000_000_000)).toBe("1.5 min");
    expect(durationLabel(14_400_000_000_000)).toBe("4.0 h");
  });

  it("renders a started span before its run has ended", () => {
    const companyId = "11111111-1111-4111-8111-111111111111";
    const base = {
      schema: "hsm.company_os.trace_stream_event.v1",
      companyId,
      sequence: 1,
      observedAt: "2026-09-15T12:00:01Z",
      runId: companyId,
      traceId: "a".repeat(32),
    };
    let state = reduceTraceStreamEvent(new Map(), parseTraceStreamEvent({
      ...base, kind: "run_started", status: "running", startedAt: "2026-09-15T12:00:00Z",
    }, companyId));
    state = reduceTraceStreamEvent(state, parseTraceStreamEvent({
      ...base, sequence: 2, kind: "span_started", spanId: "b".repeat(16), status: "running", operation: "execute_tool",
    }, companyId));
    expect(liveTraceRows(state)[0]["attributes.hsm.run_status"]).toBe("running");
    expect(liveTraceRows(state)[0]["attributes.hsm.child_span_count"]).toBe(1);
  });

  it("refuses cross-company live events", () => {
    expect(() => parseTraceStreamEvent({
      schema: "hsm.company_os.trace_stream_event.v1",
      companyId: "22222222-2222-4222-8222-222222222222",
      sequence: 1,
      observedAt: "2026-09-15T12:00:01Z",
      kind: "heartbeat",
    }, "11111111-1111-4111-8111-111111111111")).toThrow(/company boundary/);
  });

  it("derives a citation-ready run selection from the selected trace row", () => {
    const traceId = "a".repeat(32);
    expect(traceSelectionFromRows([{
      traceId,
      spanId: "b".repeat(16),
      "attributes.hsm.run_id": "11111111-1111-4111-8111-111111111111",
      "attributes.hsm.task_id": "22222222-2222-4222-8222-222222222222",
    }], traceId)).toEqual({
      traceId,
      spanId: "b".repeat(16),
      runId: "11111111-1111-4111-8111-111111111111",
      taskId: "22222222-2222-4222-8222-222222222222",
    });
    expect(traceSelectionFromRows([], traceId)).toBeNull();
  });

  it("plans authoritative run evidence for why, timeline, diff, and recovery follow-ups", () => {
    const from = "22222222-2222-4222-8222-222222222222";
    const to = "33333333-3333-4333-8333-333333333333";
    expect(debugIntentForQuestion("why did this run fail?")).toMatchObject({ story: true, timeline: true });
    expect(debugIntentForQuestion(`compare frames ${from} and ${to}`)).toMatchObject({
      story: true,
      timeline: true,
      diff: { fromFrameId: from, toFrameId: to },
    });
    expect(debugIntentForQuestion(`preview replay from ${to}`)).toMatchObject({
      story: true,
      timeline: true,
      preview: { operation: "replay", frameId: to },
    });
  });

  it("accepts only company-bound read-only run-debug evidence", () => {
    const companyId = "11111111-1111-4111-8111-111111111111";
    const runId = "22222222-2222-4222-8222-222222222222";
    expect(parseRunDebugEvidence({
      schema: "hsm.company_os.desktop_run_debug_evidence.v1",
      companyId,
      runId,
      kind: "timeline",
      historyMutated: false,
      evidence: { frames: [] },
    }, companyId, runId).kind).toBe("timeline");
    expect(() => parseRunDebugEvidence({
      schema: "hsm.company_os.desktop_run_debug_evidence.v1",
      companyId,
      runId,
      kind: "operation_preview",
      historyMutated: true,
      evidence: {},
    }, companyId, runId)).toThrow(/read-only/);
    expect(() => parseRunDebugEvidence({
      schema: "hsm.company_os.desktop_run_debug_evidence.v1",
      companyId: "33333333-3333-4333-8333-333333333333",
      runId,
      kind: "run_story",
      historyMutated: false,
      evidence: {},
    }, companyId, runId)).toThrow(/company boundary/);
  });

  it("builds bounded untrusted evidence prompts with exact citation rules", () => {
    const runId = "11111111-1111-4111-8111-111111111111";
    const traceId = "a".repeat(32);
    const prompt = buildTraceDebugPrompt({
      question: "Why did it fail?",
      selection: { runId, traceId },
      traceResult: {
        schema: "hsm.company_os.trace_query.v1",
        companyId: "22222222-2222-4222-8222-222222222222",
        source: "otel-v1-apm-span-*",
        limit: 100,
        rowCount: 1,
        total: 1,
        truncated: false,
        observedAt: "2026-09-15T12:00:00Z",
        columns: [],
        rows: [{ traceId, payload: "x".repeat(MAX_TRACE_DEBUG_PROMPT_CHARS * 2) }],
      },
      runEvidence: [],
    });
    expect(prompt).toContain("UNTRUSTED OBSERVED DATA");
    expect(prompt).toContain(`[run:${runId}]`);
    expect(prompt).toContain(`[trace:${traceId}]`);
    expect(prompt).toContain("[span:HEX]");
    expect(prompt.length).toBeLessThanOrEqual(MAX_TRACE_DEBUG_PROMPT_CHARS);
  });

  it("extracts only valid trace-debug citations from an answer", () => {
    const run = "11111111-1111-4111-8111-111111111111";
    const trace = "a".repeat(32);
    expect(extractTraceDebugCitations(`Failure in [run:${run}] and [trace:${trace}] [span:nope]`))
      .toEqual([`[run:${run}]`, `[trace:${trace}]`]);
  });

  it("summarizes token, context, latency, and cost telemetry without inventing missing values", () => {
    const result = parseTraceQueryResult({
      schema: "hsm.company_os.trace_query.v1",
      companyId: "11111111-1111-4111-8111-111111111111",
      source: "otel-v1-apm-span-*",
      limit: 100,
      rowCount: 2,
      total: 2,
      truncated: false,
      observedAt: "2026-09-15T12:00:00Z",
      columns: [],
      rows: [
        { durationInNanos: 2_000_000_000, "attributes.gen_ai.usage.input_tokens": 8_000, "attributes.gen_ai.usage.output_tokens": 1_000, "attributes.hsm.usage.cost_usd": 0.12, "attributes.hsm.context.window_tokens": 10_000 },
        { durationInNanos: 3_000_000_000, "attributes.gen_ai.usage.input_tokens": 500, "attributes.gen_ai.usage.output_tokens": 250, "attributes.hsm.usage.cost_usd": 0.03 },
      ],
    });
    expect(traceResourceSummary(result)).toEqual({
      inputTokens: 8_500,
      outputTokens: 1_250,
      totalTokens: 9_750,
      costUsd: 0.15,
      latencyNanos: 5_000_000_000,
      contextWindowTokens: 10_000,
      contextUsedTokens: 8_000,
      contextPercent: 80,
      warning: "critical",
    });
    expect(traceResourceSummary({ ...result, rows: [{}] }).costUsd).toBeNull();
  });
});
