import {
  rpcMethods,
  type EnqueueCompanyChatResult,
  type ObtainCompanyChatResult,
  type RpcMethod,
} from "../rpc/protocol.ts";
import {
  buildTraceDebugPrompt,
  debugIntentForQuestion,
  displayValue,
  extractTraceDebugCitations,
  parseRunDebugEvidence,
  parseTraceQueryResult,
  traceSelectionFromRows,
  traceStatementForQuestion,
  traceValue,
  type RunDebugEvidence,
  type TraceQueryResult,
  type TraceRow,
  type TraceSelection,
} from "./model.ts";

export interface TraceDebuggerClient {
  call<T>(method: RpcMethod, params: unknown, timeoutMs?: number): Promise<T>;
}

export interface DurableTraceDeliveryRecord {
  idempotencyKey: string;
  threadId?: string;
  content: string;
}

export interface DurableTraceDeliveryStore {
  load(): DurableTraceDeliveryRecord[];
  save(records: DurableTraceDeliveryRecord[]): void;
}

const TRACE_DELIVERY_STORAGE_KEY = "company-os.trace-debug.delivery.v1";

export const browserTraceDeliveryStore: DurableTraceDeliveryStore = {
  load() {
    if (typeof globalThis.localStorage === "undefined") return [];
    try {
      const parsed: unknown = JSON.parse(globalThis.localStorage.getItem(TRACE_DELIVERY_STORAGE_KEY) ?? "[]");
      if (!Array.isArray(parsed)) return [];
      return parsed.filter((record): record is DurableTraceDeliveryRecord => {
        if (!record || typeof record !== "object") return false;
        const value = record as Record<string, unknown>;
        return typeof value.idempotencyKey === "string" && value.idempotencyKey.length > 0 && typeof value.content === "string";
      });
    } catch {
      return [];
    }
  },
  save(records) {
    if (typeof globalThis.localStorage === "undefined") return;
    try {
      globalThis.localStorage.setItem(TRACE_DELIVERY_STORAGE_KEY, JSON.stringify(records.slice(-20)));
    } catch {
      // Storage can be unavailable in locked-down or private contexts; the
      // server-side idempotency key still protects a request already sent.
    }
  },
};

export interface TraceInvestigationInput {
  question: string;
  visibleRows: TraceRow[];
  selectedTraceId: string | null;
  threadId?: string;
  idempotencyKey: string;
  deliveryStore?: DurableTraceDeliveryStore;
}

export interface TraceInvestigationOutcome {
  traceResult: TraceQueryResult;
  selection: TraceSelection | null;
  runEvidence: RunDebugEvidence[];
  evidenceWarnings: string[];
  threadId: string;
  answer: string;
  citations: string[];
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error(`${label} is invalid`);
  return value as Record<string, unknown>;
}

function requiredText(value: unknown, label: string): string {
  if (typeof value !== "string" || !value.trim()) throw new Error(`${label} is missing`);
  return value;
}

function parseEnqueue(value: unknown): EnqueueCompanyChatResult {
  const result = record(value, "AgentChat enqueue response");
  if (result.operation !== "enqueue") throw new Error("AgentChat enqueue response has the wrong operation");
  return {
    operation: "enqueue",
    threadId: requiredText(result.threadId, "AgentChat thread id"),
    inputId: requiredText(result.inputId, "AgentChat input id"),
    idempotentNoop: result.idempotentNoop === true,
  };
}

function parseObtain(value: unknown, expectedThreadId: string): ObtainCompanyChatResult {
  const result = record(value, "AgentChat obtain response");
  if (result.operation !== "obtain") throw new Error("AgentChat obtain response has the wrong operation");
  const threadId = requiredText(result.threadId, "AgentChat thread id");
  if (threadId !== expectedThreadId) throw new Error("AgentChat response crossed the thread boundary");
  return {
    operation: "obtain",
    threadId,
    obtainedInputCount: typeof result.obtainedInputCount === "number" ? result.obtainedInputCount : 0,
    reply: requiredText(result.reply, "AgentChat reply"),
  };
}

async function flushDurableTraceDelivery(
  client: TraceDebuggerClient,
  store: DurableTraceDeliveryStore,
): Promise<void> {
  for (const pending of store.load()) {
    try {
      const enqueue = parseEnqueue(await client.call(
        rpcMethods.enqueueCompanyChat,
        {
          ...(pending.threadId ? { threadId: pending.threadId } : {}),
          inputKind: "user",
          content: pending.content,
          idempotencyKey: pending.idempotencyKey,
        },
        25_000,
      ));
      await client.call(
        rpcMethods.obtainCompanyChat,
        { threadId: enqueue.threadId },
        180_000,
      );
      store.save(store.load().filter((record) => record.idempotencyKey !== pending.idempotencyKey));
    } catch {
      return;
    }
  }
}

function selectionFromResult(result: TraceQueryResult): TraceSelection | null {
  const traceId = displayValue(traceValue(result.rows[0] ?? {}, "traceId", "trace_id"), "");
  return traceSelectionFromRows(result.rows, traceId || null);
}

export async function investigateTrace(
  client: TraceDebuggerClient,
  input: TraceInvestigationInput,
): Promise<TraceInvestigationOutcome> {
  const deliveryStore = input.deliveryStore ?? browserTraceDeliveryStore;
  await flushDurableTraceDelivery(client, deliveryStore);
  const question = input.question.trim();
  if (!question) throw new Error("Trace question is required");
  const traceResult = parseTraceQueryResult(await client.call(
    rpcMethods.queryCompanyTraces,
    { statement: traceStatementForQuestion(question), limit: 100 },
    25_000,
  ));
  const selection = traceSelectionFromRows(input.visibleRows, input.selectedTraceId) ?? selectionFromResult(traceResult);
  const intent = debugIntentForQuestion(question);
  const evidenceCalls: Array<Promise<unknown>> = [];
  if (selection?.runId) {
    evidenceCalls.push(client.call(rpcMethods.readCompanyRunStory, { runId: selection.runId }, 25_000));
    if (intent.timeline) {
      evidenceCalls.push(client.call(rpcMethods.readCompanyRunTimeline, { runId: selection.runId }, 25_000));
    }
    if (intent.diff) {
      evidenceCalls.push(client.call(rpcMethods.readCompanyRunDiff, { runId: selection.runId, ...intent.diff }, 25_000));
    }
    if (intent.preview) {
      evidenceCalls.push(client.call(rpcMethods.previewCompanyRunOperation, { runId: selection.runId, ...intent.preview }, 25_000));
    }
  }

  const settled = await Promise.allSettled(evidenceCalls);
  const runEvidence: RunDebugEvidence[] = [];
  const evidenceWarnings: string[] = [];
  for (const item of settled) {
    if (item.status === "rejected") {
      evidenceWarnings.push(item.reason instanceof Error ? item.reason.message : "Run evidence was unavailable");
      continue;
    }
    try {
      runEvidence.push(parseRunDebugEvidence(item.value, traceResult.companyId, selection?.runId));
    } catch (error: unknown) {
      evidenceWarnings.push(error instanceof Error ? error.message : "Run evidence was invalid");
    }
  }

  const content = buildTraceDebugPrompt({ question, selection, traceResult, runEvidence });
  const pending = {
    idempotencyKey: input.idempotencyKey,
    threadId: input.threadId,
    content,
  } satisfies DurableTraceDeliveryRecord;
  deliveryStore.save([
    ...deliveryStore.load().filter((record) => record.idempotencyKey !== input.idempotencyKey),
    pending,
  ]);
  const enqueue = parseEnqueue(await client.call(rpcMethods.enqueueCompanyChat, {
    ...(input.threadId ? { threadId: input.threadId } : {}),
    inputKind: "user",
    content,
    idempotencyKey: input.idempotencyKey,
  }, 25_000));
  if (input.threadId && enqueue.threadId !== input.threadId) {
    throw new Error("AgentChat enqueue crossed the thread boundary");
  }
  deliveryStore.save(deliveryStore.load().map((record) =>
    record.idempotencyKey === input.idempotencyKey
      ? { ...record, threadId: enqueue.threadId }
      : record,
  ));
  const obtained = parseObtain(await client.call(
    rpcMethods.obtainCompanyChat,
    { threadId: enqueue.threadId },
    180_000,
  ), enqueue.threadId);
  deliveryStore.save(deliveryStore.load().filter((record) => record.idempotencyKey !== input.idempotencyKey));
  return {
    traceResult,
    selection,
    runEvidence,
    evidenceWarnings,
    threadId: enqueue.threadId,
    answer: obtained.reply,
    citations: extractTraceDebugCitations(obtained.reply),
  };
}
