import { useCallback, useEffect, useRef, useState } from "react";

import { Button } from "../connectors/ui.tsx";
import { CompanyOsRpcClient } from "../rpc/client.ts";
import { rpcMethods } from "../rpc/protocol.ts";
import { investigateTrace } from "./debugger.ts";
import { loadTraceQuestionQueue, moveTraceQueueItem, saveTraceQuestionQueue, updateTraceQueueItem, type TraceQueuedQuestion } from "./queue.ts";
import {
  displayValue,
  durationLabel,
  liveSpanResult,
  liveTraceRows,
  LATEST_TRACE_STATEMENT,
  parseTraceQueryResult,
  parseTraceStreamEvent,
  reduceTraceStreamEvent,
  timeLabel,
  traceResourceSummary,
  TRACE_RECIPES,
  traceSpansStatement,
  traceValue,
  type TraceQueryResult,
  type TraceRow,
  type LiveTraceRuns,
} from "./model.ts";

const c = {
  panel: "#171915",
  raised: "#20231d",
  line: "#30352c",
  lineStrong: "#4a5142",
  text: "#f0f2e9",
  muted: "#9ba390",
  accent: "#b6f36b",
  danger: "#ff9b8e",
  warm: "#f3bd72",
  info: "#8eb7ff",
};

type Investigation = {
  id: number;
  question: string;
  status?: "running" | "answered" | "failed";
  result?: TraceQueryResult;
  answer?: string;
  citations?: string[];
  runId?: string;
  threadId?: string;
  evidenceKinds?: string[];
  evidenceWarnings?: string[];
  error?: string;
};

export function TraceExplorerView({ client }: { client: CompanyOsRpcClient }) {
  const [latest, setLatest] = useState<TraceQueryResult | null>(null);
  const [latestError, setLatestError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(true);
  const [live, setLive] = useState(true);
  const [streamState, setStreamState] = useState<"connecting" | "live" | "paused" | "unavailable">("connecting");
  const [liveRuns, setLiveRuns] = useState<LiveTraceRuns>(() => new Map());
  const [selectedTraceId, setSelectedTraceId] = useState<string | null>(null);
  const [spans, setSpans] = useState<TraceQueryResult | null>(null);
  const [spansError, setSpansError] = useState<string | null>(null);
  const [question, setQuestion] = useState("");
  const [investigations, setInvestigations] = useState<Investigation[]>([]);
  const [asking, setAsking] = useState(false);
  const [debugThreadId, setDebugThreadId] = useState<string | undefined>();
  const [retryingDeliveryId, setRetryingDeliveryId] = useState<number | null>(null);
  const refreshInFlight = useRef(false);
  const askEpoch = useRef(0);
  const activeInvestigationId = useRef<number | null>(null);

  const query = useCallback(async (statement: string, limit = 100) => {
    const value = await client.call<unknown>(rpcMethods.queryCompanyTraces, { statement, limit }, 25_000);
    return parseTraceQueryResult(value);
  }, [client]);

  const loadLatest = useCallback(async () => {
    if (refreshInFlight.current) return;
    refreshInFlight.current = true;
    setRefreshing(true);
    try {
      setLatest(await query(LATEST_TRACE_STATEMENT, 100));
      setLatestError(null);
    } catch (error: unknown) {
      setLatestError(error instanceof Error ? error.message : "Trace projection is unavailable");
    } finally {
      refreshInFlight.current = false;
      setRefreshing(false);
    }
  }, [query]);

  useEffect(() => {
    void loadLatest();
    if (!live) return;
    const timer = setInterval(() => void loadLatest(), 30_000);
    return () => clearInterval(timer);
  }, [live, loadLatest]);

  useEffect(() => {
    setLiveRuns(new Map());
    if (!live) {
      setStreamState("paused");
      return;
    }
    let stopped = false;
    let cancel: (() => void) | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const reconnect = () => {
      if (stopped || retry) return;
      setStreamState("unavailable");
      retry = setTimeout(() => { retry = undefined; connect(); }, 1_500);
    };
    const connect = () => {
      if (stopped) return;
      setStreamState("connecting");
      void client.subscribe<unknown>(rpcMethods.watchCompanyTraces, {}, (value) => {
        if (stopped) return;
        try {
          const event = parseTraceStreamEvent(value);
          setLiveRuns((current) => reduceTraceStreamEvent(current, event));
          if (event.kind === "error") {
            cancel?.();
            reconnect();
          } else {
            setStreamState("live");
          }
        } catch {
          cancel?.();
          reconnect();
        }
      }, reconnect).then((unsubscribe) => { cancel = unsubscribe; }).catch(reconnect);
    };
    connect();
    return () => { stopped = true; cancel?.(); if (retry) clearTimeout(retry); };
  }, [client, live]);

  const selectedLiveRun = [...liveRuns.values()].find((run) => run.traceId === selectedTraceId);

  useEffect(() => {
    setSpans(null);
    setSpansError(null);
    if (!selectedTraceId || selectedLiveRun) return;
    let cancelled = false;
    void query(traceSpansStatement(selectedTraceId), 200)
      .then((result) => { if (!cancelled) setSpans(result); })
      .catch((error: unknown) => { if (!cancelled) setSpansError(error instanceof Error ? error.message : "Span sequence is unavailable"); });
    return () => { cancelled = true; };
  }, [query, selectedLiveRun, selectedTraceId]);

  const streamedRows = liveTraceRows(liveRuns);
  const liveRunIds = new Set(streamedRows.map((row) => displayValue(traceValue(row, "attributes.hsm.run_id"), "")));
  const rows = [...streamedRows, ...(latest?.rows ?? []).filter((row) => !liveRunIds.has(displayValue(traceValue(row, "attributes.hsm.run_id"), "")))];
  const displayedSpans = selectedLiveRun ? liveSpanResult(selectedLiveRun) : spans;
  const runningCount = [...liveRuns.values()].filter((run) => run.status === "running").length;
  const activeResources = traceResourceSummary(displayedSpans ?? latest ?? { rows: [] });
  const [queuedQuestions, setQueuedQuestions] = useState<TraceQueuedQuestion[]>(() => loadTraceQuestionQueue());

  useEffect(() => {
    saveTraceQuestionQueue(queuedQuestions);
  }, [queuedQuestions]);

  const ask = useCallback(async (prompt = question) => {
    const clean = prompt.trim();
    if (!clean) return;
    if (asking) {
      setQueuedQuestions((current) => [...current, {
        id: `trace-queue-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
        question: clean,
        queuedAt: Date.now(),
      }].slice(-20));
      setQuestion("");
      return;
    }
    const id = Date.now();
    const epoch = ++askEpoch.current;
    activeInvestigationId.current = id;
    setQuestion("");
    setAsking(true);
    setInvestigations((current) => [...current, { id, question: clean, status: "running" }]);
    try {
      const outcome = await investigateTrace(client, {
        question: clean,
        visibleRows: rows,
        selectedTraceId,
        threadId: debugThreadId,
        idempotencyKey: `desktop-trace-debug-${id}-${epoch}`,
      });
      if (askEpoch.current !== epoch) return;
      setDebugThreadId(outcome.threadId);
      setInvestigations((current) => current.map((item) => item.id === id ? {
        ...item,
        status: "answered",
        result: outcome.traceResult,
        answer: outcome.answer,
        citations: outcome.citations,
        runId: outcome.selection?.runId,
        threadId: outcome.threadId,
        evidenceKinds: outcome.runEvidence.map((evidence) => evidence.kind),
        evidenceWarnings: outcome.evidenceWarnings,
      } : item));
    } catch (error: unknown) {
      if (askEpoch.current !== epoch) return;
      const message = error instanceof Error ? error.message : "Trace query failed";
      setInvestigations((current) => current.map((item) => item.id === id ? { ...item, status: "failed", threadId: debugThreadId, error: message } : item));
    } finally {
      if (askEpoch.current === epoch) {
        activeInvestigationId.current = null;
        setAsking(false);
      }
    }
  }, [asking, client, debugThreadId, question, rows, selectedTraceId]);

  useEffect(() => {
    if (asking || queuedQuestions.length === 0) return;
    const [next, ...rest] = queuedQuestions;
    setQueuedQuestions(rest);
    void ask(next.question);
  }, [ask, asking, queuedQuestions]);

  const cancelAsk = useCallback(() => {
    ++askEpoch.current;
    const activeId = activeInvestigationId.current;
    activeInvestigationId.current = null;
    setAsking(false);
    if (activeId !== null) {
      setInvestigations((current) => current.map((item) => item.id === activeId && !item.answer
        ? { ...item, status: "failed", error: "Cancelled by operator. The durable input remains recoverable in AgentChat." }
        : item));
    }
  }, []);

  const retryDelivery = useCallback(async (item: Investigation) => {
    if (!item.threadId) return;
    setRetryingDeliveryId(item.id);
    try {
      await client.call(rpcMethods.retryDelivery, { chatId: item.threadId }, 25_000);
      setInvestigations((current) => current.map((candidate) => candidate.id === item.id
        ? { ...candidate, status: "running", error: "Retry requested. Waiting for the durable AgentChat delivery to settle." }
        : candidate));
    } catch (error: unknown) {
      const message = error instanceof Error ? error.message : "Delivery retry failed";
      setInvestigations((current) => current.map((candidate) => candidate.id === item.id
        ? { ...candidate, error: `${candidate.error ?? "Delivery failed"} · ${message}` }
        : candidate));
    } finally {
      setRetryingDeliveryId(null);
    }
  }, [client]);
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 32, paddingBottom: 60 }}>
      <div style={{ display: "flex", flexDirection: "column", borderWidth: 1, borderColor: c.line, backgroundColor: c.panel }}>
        <div style={{ padding: 20, display: "flex", alignItems: "center", justifyContent: "space-between", gap: 20, borderBottomWidth: 1, borderColor: c.line }}>
          <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 9 }}>
              <StatusDot status={streamState === "live" ? "success" : streamState === "unavailable" ? "failed" : "paused"} />
              <text style={{ color: c.text, fontSize: 19, fontWeight: 650 }}>Flight recorder</text>
            </div>
            <text style={{ color: c.muted, fontSize: 12 }}>
              {streamState === "connecting" ? "Connecting to live span stream…" : streamState === "unavailable" ? `Reconnecting to live span stream · ${rows.length} historical runs` : `${rows.length} recent runs · ${runningCount} live · history observed ${timeLabel(latest?.observedAt)}`}
            </text>
          </div>
          <div style={{ display: "flex", gap: 8 }}>
            <Button onClick={() => setLive((value) => !value)}>{live ? "Pause live" : "Resume live"}</Button>
            <Button onClick={() => void loadLatest()} disabled={refreshing}>Refresh</Button>
          </div>
        </div>

        {latestError ? (
          <div style={{ margin: 18, padding: 14, borderWidth: 1, borderColor: c.warm, backgroundColor: c.raised, display: "flex", flexDirection: "column", gap: 6 }}>
            <text style={{ color: c.text, fontSize: 14, fontWeight: 650 }}>Trace projection unavailable</text>
            <text style={{ color: c.warm, fontSize: 12 }}>{latestError}</text>
          </div>
        ) : rows.length === 0 && !refreshing ? (
          <div style={{ padding: 44, display: "flex", flexDirection: "column", gap: 8, alignItems: "center" }}>
            <text style={{ color: c.text, fontSize: 17, fontWeight: 650 }}>No projected traces yet</text>
            <text style={{ color: c.muted, fontSize: 12 }}>Start a governed run. Running spans stream here immediately; completed history reconciles from OpenSearch.</text>
          </div>
        ) : (
          <TraceTable rows={rows} selectedTraceId={selectedTraceId} onSelect={setSelectedTraceId} spans={displayedSpans} spansError={spansError} />
        )}
      </div>

      <div style={{ display: "flex", flexDirection: "column", borderWidth: 1, borderColor: c.line, backgroundColor: c.panel }}>
        <div style={{ padding: 20, borderBottomWidth: 1, borderColor: c.line, display: "flex", flexDirection: "column", gap: 10 }}>
          <text style={{ color: c.muted, fontSize: 10, fontWeight: 650 }}>CHAT DEBUGGER</text>
          <text style={{ color: c.text, fontSize: 20, fontWeight: 650 }}>Ask the trace fleet</text>
          <text style={{ color: c.muted, fontSize: 12, maxWidth: 760 }}>Ask in plain language or paste one PPL pipeline. The debugger queries bounded trace evidence, pivots into the authoritative run story and workflow frames, then answers on one durable AgentChat thread with span citations.</text>
          <text style={{ color: debugThreadId ? c.accent : c.muted, fontSize: 10 }}>{debugThreadId ? `DURABLE DEBUG THREAD · ${debugThreadId}` : "A DURABLE DEBUG THREAD WILL BE CREATED ON FIRST ASK"}</text>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {TRACE_RECIPES.map((recipe) => <Recipe key={recipe.label} label={recipe.label} disabled={false} onClick={() => void ask(recipe.question)} />)}
          </div>
          {queuedQuestions.length ? (
            <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 4, padding: 12, borderWidth: 1, borderColor: c.lineStrong, backgroundColor: c.raised }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
                <text style={{ color: c.text, fontSize: 10, fontWeight: 700 }}>QUEUED QUESTIONS · {queuedQuestions.length}</text>
                <text style={{ color: c.muted, fontSize: 10 }}>SAVED ON THIS DEVICE · RUNS IN ORDER</text>
              </div>
              {queuedQuestions.map((queued, index) => (
                <QueuedQuestionRow
                  key={queued.id}
                  queued={queued}
                  position={index + 1}
                  first={index === 0}
                  last={index === queuedQuestions.length - 1}
                  onEdit={(value) => setQueuedQuestions((current) => updateTraceQueueItem(current, queued.id, value))}
                  onMove={(direction) => setQueuedQuestions((current) => moveTraceQueueItem(current, queued.id, direction))}
                  onRemove={() => setQueuedQuestions((current) => current.filter((item) => item.id !== queued.id))}
                />
              ))}
            </div>
          ) : null}
        </div>

        <div style={{ maxHeight: 440, overflowY: "auto", padding: 20, display: "flex", flexDirection: "column", gap: 20 }}>
          {investigations.length === 0 ? (
            <div style={{ minHeight: 110, borderWidth: 1, borderColor: c.lineStrong, padding: 22, display: "flex", flexDirection: "column", justifyContent: "center", gap: 6 }}>
              <text style={{ color: c.text, fontSize: 14, fontWeight: 650 }}>Start with a failure shape</text>
              <text style={{ color: c.muted, fontSize: 12 }}>Try “Which traces called a model but no tool?” or paste a bounded PPL query.</text>
            </div>
          ) : investigations.map((item) => (
            <div key={item.id} style={{ display: "flex", flexDirection: "column", gap: 12 }}>
              <div style={{ alignSelf: "flex-end", maxWidth: 700, padding: 11, paddingLeft: 14, paddingRight: 14, borderRadius: 10, backgroundColor: c.text }}>
                <text style={{ color: c.panel, fontSize: 13 }}>{item.question}</text>
              </div>
              <div style={{ borderLeftWidth: 2, borderColor: c.lineStrong, paddingLeft: 14, display: "flex", flexDirection: "column", gap: 9 }}>
                <text style={{ color: item.status === "failed" ? c.danger : item.status === "answered" ? c.accent : c.info, fontSize: 9, fontWeight: 700 }}>
                  {item.status === "failed" ? "DELIVERY NEEDS ATTENTION" : item.status === "answered" ? "ANSWERED · EVIDENCE ATTACHED" : "LIVE · QUERYING TRACE INDEX + AGENTCHAT"}
                </text>
                {!item.result && !item.error ? <text style={{ color: c.muted, fontSize: 12 }}>Tracing the evidence…</text> : null}
                {item.error ? (
                  <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
                    <text style={{ color: c.danger, fontSize: 12 }}>{item.error}</text>
                    {item.threadId ? <Button onClick={() => void retryDelivery(item)} disabled={retryingDeliveryId === item.id}>{retryingDeliveryId === item.id ? "Retrying…" : "Retry delivery"}</Button> : null}
                  </div>
                ) : null}
                {item.answer ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 9 }}>
                    <markdown source={item.answer} style={{ color: c.text, fontSize: 13, maxWidth: 760 }} />
                    {item.citations?.length ? <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>{item.citations.map((citation) => <Citation key={citation} value={citation} />)}</div> : <text style={{ color: c.warm, fontSize: 10 }}>NO VALID EVIDENCE CITATIONS RETURNED</text>}
                    {item.evidenceKinds?.length ? <text style={{ color: c.muted, fontSize: 10 }}>EVIDENCE · {item.evidenceKinds.join(" · ").toUpperCase()}</text> : null}
                    {item.evidenceWarnings?.map((warning) => <text key={warning} style={{ color: c.warm, fontSize: 10 }}>EVIDENCE GAP · {warning}</text>)}
                    {item.runId ? <DebugPivots item={item} disabled={asking} onAsk={(value) => void ask(value)} /> : null}
                  </div>
                ) : null}
                {item.result ? (
                  <>
                    <text style={{ color: c.muted, fontSize: 11 }}>RAW TRACE EVIDENCE · {item.result.rowCount} matching row{item.result.rowCount === 1 ? "" : "s"}</text>
                    <GenericResultTable result={item.result} />
                    <text style={{ color: c.muted, fontSize: 10 }}>READ ONLY · OBSERVED {timeLabel(item.result.observedAt)}{item.result.truncated ? " · BOUNDED RESULT" : ""}</text>
                  </>
                ) : null}
              </div>
            </div>
          ))}
        </div>

        <div style={{ padding: 14, paddingLeft: 20, paddingRight: 20, borderTopWidth: 1, borderColor: c.line, backgroundColor: c.raised, display: "flex", flexDirection: "column", gap: 9 }}>
          <ResourceStrip summary={activeResources} />
          <text style={{ color: streamState === "live" ? c.accent : streamState === "unavailable" ? c.danger : c.warm, fontSize: 9, fontWeight: 700 }}>
            TRACE STREAM · {streamState === "live" ? "CONNECTED" : streamState === "connecting" ? "CONNECTING" : streamState === "paused" ? "PAUSED" : "RECONNECTING"}
            {queuedQuestions.length ? ` · ${queuedQuestions.length} QUEUED LOCALLY` : ""}
          </text>
          <div style={{ display: "flex", gap: 10 }}>
            <input
              value={question}
              placeholder="Ask why runs fail, loop, slow down, or skip tools…"
              onChange={(event) => setQuestion(event.value ?? "")}
              onKeyDown={(event) => { if (event.key === "escape" && asking) cancelAsk(); else if (event.key === "enter") void ask(); }}
              style={{ flexGrow: 1, height: 42, paddingLeft: 13, paddingRight: 13, borderWidth: 1, borderColor: activeResources.warning === "critical" ? c.danger : activeResources.warning === "warning" ? c.warm : c.lineStrong, backgroundColor: c.panel, color: c.text, fontSize: 13 }}
            />
            {asking ? <Button onClick={cancelAsk}>Cancel (Esc)</Button> : null}
            <Button primary onClick={() => void ask()} disabled={asking || !question.trim()}>{asking ? "Reasoning…" : "Ask"}</Button>
          </div>
        </div>
      </div>
    </div>
  );
}

function Citation({ value }: { value: string }) {
  return <div style={{ padding: 5, paddingLeft: 8, paddingRight: 8, borderRadius: 6, borderWidth: 1, borderColor: c.lineStrong, backgroundColor: c.raised }}><text style={{ color: c.info, fontSize: 9 }}>{value}</text></div>;
}

function DebugPivots({ item, disabled, onAsk }: { item: Investigation; disabled: boolean; onAsk(value: string): void }) {
  const frames = (item.citations ?? []).filter((citation) => citation.startsWith("[frame:")).map((citation) => citation.slice(7, -1));
  return <div style={{ display: "flex", gap: 7, flexWrap: "wrap" }}>
    <Recipe label="Why" disabled={disabled} onClick={() => onAsk(`Why did run ${item.runId} behave this way?`)} />
    <Recipe label="Timeline" disabled={disabled} onClick={() => onAsk(`Show the timeline for run ${item.runId}`)} />
    <Recipe label="Recovery options" disabled={disabled} onClick={() => onAsk(`What recovery actions are legal for run ${item.runId}?`)} />
    {frames.length >= 2 ? <Recipe label="Diff cited frames" disabled={disabled} onClick={() => onAsk(`Compare frames ${frames[0]} and ${frames[1]} for run ${item.runId}`)} /> : null}
    {frames[0] ? <Recipe label="Preview replay" disabled={disabled} onClick={() => onAsk(`Preview replay from ${frames[0]} for run ${item.runId}`)} /> : null}
  </div>;
}

function TraceTable({ rows, selectedTraceId, onSelect, spans, spansError }: {
  rows: TraceRow[];
  selectedTraceId: string | null;
  onSelect(traceId: string | null): void;
  spans: TraceQueryResult | null;
  spansError: string | null;
}) {
  return (
    <div style={{ overflowX: "auto", display: "flex", flexDirection: "column" }}>
      <TableRow header values={["", "RUN / TRACE", "AGENT", "STATE", "DURATION", "SPANS", "QUALITY", "RESOURCES", "OBSERVED"]} />
      {rows.map((row, index) => {
        const traceId = displayValue(traceValue(row, "traceId", "trace_id"), "");
        const runId = displayValue(traceValue(row, "attributes.hsm.run_id", "run_id"), "");
        const status = displayValue(traceValue(row, "attributes.hsm.run_status", "status"), "unknown").toLowerCase();
        const agent = displayValue(traceValue(row, "attributes.gen_ai.agent.name", "name"));
        const verdict = displayValue(traceValue(row, "attributes.eval.verdict"));
        const score = traceValue(row, "attributes.eval.score");
        const quality = verdict === "—" ? verdict : `${verdict}${typeof score === "number" ? ` · ${score.toFixed(2)}` : ""}`;
        const canExpand = /^[0-9a-f]{32}$/i.test(traceId);
        const expanded = canExpand && selectedTraceId === traceId;
        const resources = traceResourceSummary({ rows: [row] });
        return (
          <div key={`${traceId}-${index}`} style={{ display: "flex", flexDirection: "column", borderTopWidth: 1, borderColor: c.line }}>
            <div onClick={() => { if (canExpand) onSelect(expanded ? null : traceId); }} style={{ display: "flex", minWidth: 1090, minHeight: 54, alignItems: "center", cursor: canExpand ? "pointer" : "default", hover: { backgroundColor: c.raised } }}>
              <Cell width={38} text={expanded ? "−" : "+"} muted />
              <div style={{ width: 240, padding: 9, paddingLeft: 12, paddingRight: 12, display: "flex", flexDirection: "column", gap: 3, flexShrink: 0 }}>
                <text style={{ color: c.text, fontSize: 12, fontWeight: 650 }}>{runId || displayValue(row.name)}</text>
                <text style={{ color: c.muted, fontSize: 10 }}>trace {traceId || "unavailable"}</text>
              </div>
              <Cell width={150} text={agent} />
              <div style={{ width: 100, padding: 9, display: "flex", gap: 7, alignItems: "center", flexShrink: 0 }}><StatusDot status={status} /><text style={{ color: c.text, fontSize: 10 }}>{status.toUpperCase()}</text></div>
              <Cell width={100} text={durationLabel(traceValue(row, "durationInNanos", "duration_in_nanos"))} muted />
              <Cell width={70} text={displayValue(traceValue(row, "attributes.hsm.child_span_count"), "0")} muted />
              <Cell width={120} text={quality} muted />
              <Cell width={150} text={resourceLabel(resources)} muted />
              <Cell width={120} text={timeLabel(traceValue(row, "endTime"))} muted />
            </div>
            {expanded ? <SpanSequence result={spans} error={spansError} /> : null}
          </div>
        );
      })}
    </div>
  );
}

function TableRow({ values, header = false }: { values: string[]; header?: boolean }) {
  const widths = [38, 240, 150, 100, 100, 70, 120, 150, 120];
  return <div style={{ display: "flex", minWidth: 1090, backgroundColor: header ? c.raised : c.panel }}>{values.map((value, index) => <Cell key={`${value}-${index}`} width={widths[index] ?? 140} text={value} muted={header} header={header} />)}</div>;
}

function Cell({ width, text, muted = false, header = false }: { width: number; text: string; muted?: boolean; header?: boolean }) {
  return <div style={{ width, padding: header ? 8 : 9, paddingLeft: 12, paddingRight: 12, flexShrink: 0 }}><text style={{ color: muted ? c.muted : c.text, fontSize: header ? 9 : 11, fontWeight: header ? 650 : 450 }}>{text}</text></div>;
}

function SpanSequence({ result, error }: { result: TraceQueryResult | null; error: string | null }) {
  if (error) return <div style={{ padding: 16, paddingLeft: 50, borderTopWidth: 1, borderColor: c.line }}><text style={{ color: c.danger, fontSize: 12 }}>{error}</text></div>;
  if (!result) return <div style={{ padding: 16, paddingLeft: 50, borderTopWidth: 1, borderColor: c.line }}><text style={{ color: c.muted, fontSize: 12 }}>Loading span sequence…</text></div>;
  return (
    <div style={{ padding: 14, paddingLeft: 50, borderTopWidth: 1, borderColor: c.line, backgroundColor: c.raised, display: "flex", flexDirection: "column", gap: 1 }}>
      <text style={{ color: c.muted, fontSize: 9, fontWeight: 650 }}>SPAN SEQUENCE</text>
      {result.rows.map((span, index) => {
        const operation = displayValue(traceValue(span, "attributes.gen_ai.operation.name"), "span");
        const detail = displayValue(traceValue(span, "attributes.hsm.error_code", "attributes.gen_ai.tool.name", "attributes.gen_ai.request.model"));
        const resources = traceResourceSummary({ rows: [span] });
        return <div key={`${displayValue(span.spanId)}-${index}`} style={{ minHeight: 34, display: "flex", alignItems: "center", borderBottomWidth: 1, borderColor: c.line }}>
          <Cell width={140} text={operation.toUpperCase()} muted />
          <Cell width={300} text={displayValue(span.name)} />
          <Cell width={100} text={durationLabel(traceValue(span, "durationInNanos"))} muted />
          <Cell width={240} text={detail} muted />
          <Cell width={180} text={resourceLabel(resources)} muted />
        </div>;
      })}
    </div>
  );
}

function resourceLabel(summary: ReturnType<typeof traceResourceSummary>): string {
  const tokens = summary.totalTokens === null ? null : `${summary.totalTokens.toLocaleString()} tok`;
  const cost = summary.costUsd === null ? null : `$${summary.costUsd.toFixed(summary.costUsd < 0.01 ? 4 : 2)}`;
  return [tokens, cost].filter(Boolean).join(" · ") || "telemetry pending";
}

function ResourceStrip({ summary }: { summary: ReturnType<typeof traceResourceSummary> }) {
  const warning = summary.warning === "critical" ? "CONTEXT CRITICAL" : summary.warning === "warning" ? "CONTEXT WARNING" : null;
  const color = summary.warning === "critical" ? c.danger : summary.warning === "warning" ? c.warm : c.muted;
  return <div style={{ display: "flex", gap: 14, alignItems: "center", flexWrap: "wrap" }}>
    <text style={{ color: c.muted, fontSize: 9, fontWeight: 650 }}>RUN RESOURCES</text>
    <text style={{ color, fontSize: 10 }}>TOKENS {summary.totalTokens?.toLocaleString() ?? "—"}</text>
    <text style={{ color: c.muted, fontSize: 10 }}>LATENCY {durationLabel(summary.latencyNanos)}</text>
    <text style={{ color: c.muted, fontSize: 10 }}>COST {summary.costUsd === null ? "—" : `$${summary.costUsd.toFixed(4)}`}</text>
    <text style={{ color, fontSize: 10 }}>CONTEXT {summary.contextPercent === null ? "—" : `${summary.contextPercent}%`}</text>
    {warning ? <text style={{ color, fontSize: 10, fontWeight: 700 }}>{warning}</text> : null}
  </div>;
}

function GenericResultTable({ result }: { result: TraceQueryResult }) {
  const names = (result.columns.length ? result.columns.map((column) => column.name) : Object.keys(result.rows[0] ?? {})).slice(0, 8);
  return (
    <div style={{ overflowX: "auto", display: "flex", flexDirection: "column", borderWidth: 1, borderColor: c.line }}>
      <div style={{ display: "flex", minWidth: Math.max(520, names.length * 160), backgroundColor: c.raised }}>
        {names.map((name) => <Cell key={name} width={160} text={name.toUpperCase()} muted header />)}
      </div>
      {result.rows.map((row, index) => <div key={index} style={{ display: "flex", minWidth: Math.max(520, names.length * 160), borderTopWidth: 1, borderColor: c.line }}>
        {names.map((name) => <Cell key={name} width={160} text={displayValue(row[name])} muted />)}
      </div>)}
      {result.rows.length === 0 ? <div style={{ padding: 18 }}><text style={{ color: c.muted, fontSize: 12 }}>No matching spans in this company.</text></div> : null}
    </div>
  );
}

function QueuedQuestionRow({
  queued,
  position,
  first,
  last,
  onEdit,
  onMove,
  onRemove,
}: {
  queued: TraceQueuedQuestion;
  position: number;
  first: boolean;
  last: boolean;
  onEdit(value: string): void;
  onMove(direction: -1 | 1): void;
  onRemove(): void;
}) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
      <text style={{ color: c.muted, fontSize: 10, width: 18 }}>{position}.</text>
      <input
        value={queued.question}
        aria-label="Edit queued trace question"
        onChange={(event) => onEdit(event.value ?? "")}
        style={{ flexGrow: 1, minWidth: 0, height: 34, paddingLeft: 10, paddingRight: 10, borderWidth: 1, borderColor: c.line, backgroundColor: c.panel, color: c.text, fontSize: 12 }}
      />
      <QueueAction label="↑" hint="Move up" disabled={first} onClick={() => onMove(-1)} />
      <QueueAction label="↓" hint="Move down" disabled={last} onClick={() => onMove(1)} />
      <QueueAction label="×" hint="Remove" danger onClick={onRemove} />
    </div>
  );
}

function QueueAction({
  label,
  hint,
  disabled = false,
  danger = false,
  onClick,
}: {
  label: string;
  hint: string;
  disabled?: boolean;
  danger?: boolean;
  onClick(): void;
}) {
  return (
    <div
      tabIndex={disabled ? -1 : 0}
      aria-label={hint}
      onClick={() => { if (!disabled) onClick(); }}
      onKeyDown={(event) => { if (!disabled && (event.key === "enter" || event.key === "space")) onClick(); }}
      style={{ width: 28, height: 28, display: "flex", alignItems: "center", justifyContent: "center", borderWidth: 1, borderColor: disabled ? c.line : danger ? c.danger : c.lineStrong, color: disabled ? c.muted : danger ? c.danger : c.text, opacity: disabled ? 0.45 : 1, cursor: disabled ? "default" : "pointer" }}
    >
      <text style={{ color: disabled ? c.muted : danger ? c.danger : c.text, fontSize: 14, fontWeight: 700 }}>{label}</text>
    </div>
  );
}

function Recipe({ label, disabled, onClick }: { label: string; disabled: boolean; onClick(): void }) {
  return <div tabIndex={disabled ? -1 : 0} onClick={() => { if (!disabled) onClick(); }} style={{ padding: 7, paddingLeft: 11, paddingRight: 11, borderRadius: 99, opacity: disabled ? 0.5 : 1, cursor: disabled ? "default" : "pointer", borderWidth: 1, borderColor: c.lineStrong, hover: disabled ? undefined : { borderColor: c.text } }}><text style={{ color: c.muted, fontSize: 10, fontWeight: 650 }}>{label.toUpperCase()}</text></div>;
}

function StatusDot({ status }: { status: string }) {
  const color = ["success", "completed"].includes(status) ? c.accent
    : ["error", "failed"].includes(status) ? c.danger
      : ["cancelled", "canceled", "paused"].includes(status) ? c.warm
        : ["running", "waiting"].includes(status) ? c.info : c.muted;
  return <div style={{ width: 7, height: 7, borderRadius: 99, backgroundColor: color, flexShrink: 0 }} />;
}
