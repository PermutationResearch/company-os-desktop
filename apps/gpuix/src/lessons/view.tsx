import { useCallback, useEffect, useState } from "react";

import { CompanyOsRpcClient } from "../rpc/client.ts";
import {
  parseRecurringOverrides,
  rpcMethods,
  type RecurringOverridePattern,
  type RecurringOverrides,
} from "../rpc/protocol.ts";

const colors = {
  panel: "#171915",
  panelRaised: "#20231d",
  line: "#30352c",
  text: "#f0f2e9",
  muted: "#9ba390",
  accent: "#b6f36b",
  danger: "#ff9b8e",
};

type LessonsState =
  | { phase: "loading" }
  | { phase: "ready"; data: RecurringOverrides }
  | { phase: "blocked"; message: string };

/**
 * A small, human-readable view of recurring choices. It intentionally has no
 * action that can promote, save, or alter policy.
 */
export function LessonsView({ client }: { client: CompanyOsRpcClient }) {
  const [state, setState] = useState<LessonsState>({ phase: "loading" });
  const [expanded, setExpanded] = useState<string | null>(null);

  const load = useCallback(async () => {
    setState({ phase: "loading" });
    try {
      const value = await client.call<unknown>(rpcMethods.readCompanyRecurringOverrides, {});
      setState({ phase: "ready", data: parseRecurringOverrides(value) });
    } catch (error: unknown) {
      setState({
        phase: "blocked",
        message: error instanceof Error ? error.message : "Lessons are unavailable",
      });
    }
  }, [client]);

  useEffect(() => {
    void load();
  }, [load]);

  if (state.phase === "loading") {
    return <text style={{ color: colors.muted, fontSize: 14 }}>Looking for repeated choices…</text>;
  }
  if (state.phase === "blocked") {
    return (
      <div style={{ maxWidth: 660, padding: 20, borderRadius: 14, backgroundColor: colors.panel, borderWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 12 }}>
        <text style={{ color: colors.text, fontSize: 18, fontWeight: 650 }}>Lessons are unavailable</text>
        <text style={{ color: colors.danger, fontSize: 12 }}>{state.message}</text>
        <TextAction label="Try again" onClick={() => void load()} />
      </div>
    );
  }

  return (
    <div style={{ maxWidth: 820, display: "flex", flexDirection: "column", gap: 24, paddingBottom: 48 }}>
      <text style={{ color: colors.muted, fontSize: 14, maxWidth: 620 }}>
        Company OS keeps an eye on decisions people change more than once. You decide whether any pattern deserves a closer look.
      </text>
      {state.data.patterns.length === 0 ? (
        <div style={{ paddingTop: 14, display: "flex", flexDirection: "column", gap: 8 }}>
          <text style={{ color: colors.text, fontSize: 18, fontWeight: 650 }}>Nothing repeated yet</text>
          <text style={{ color: colors.muted, fontSize: 13, maxWidth: 560 }}>
            When people make the same different choice in two separate decisions, it will appear here with the original evidence.
          </text>
        </div>
      ) : (
        state.data.patterns.map((pattern) => (
          <RecurringChoice
            key={pattern.id}
            pattern={pattern}
            expanded={expanded === pattern.id}
            onToggle={() => setExpanded((current) => current === pattern.id ? null : pattern.id)}
          />
        ))
      )}
      <text style={{ color: colors.muted, fontSize: 12, maxWidth: 650, paddingTop: 8 }}>
        Nothing changes automatically. A person reviews any possible lesson before it can enter governed evaluation.
      </text>
    </div>
  );
}

function RecurringChoice({ pattern, expanded, onToggle }: { pattern: RecurringOverridePattern; expanded: boolean; onToggle(): void }) {
  const latest = pattern.occurrences[0]!;
  const matureLabel = pattern.matureOutcomeEpisodeCount === 0
    ? "Outcome evidence is still pending."
    : `Mature outcome evidence is attached to ${pattern.matureOutcomeEpisodeCount} of ${pattern.count} decisions. It does not establish success.`;
  return (
    <div style={{ borderTopWidth: 1, borderColor: colors.line, paddingTop: 20, display: "flex", flexDirection: "column", gap: 12 }}>
      <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
        <text style={{ color: colors.text, fontSize: 22, fontWeight: 650 }}>
          People chose {pattern.selectedOption} over {pattern.recommendedOption} {pattern.count} times
        </text>
        <text style={{ color: colors.muted, fontSize: 13 }}>{latest.question}</text>
      </div>
      <text style={{ color: colors.text, fontSize: 14, maxWidth: 650 }}>“{latest.reason}”</text>
      <text style={{ color: colors.muted, fontSize: 12 }}>{matureLabel}</text>
      <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
        <TextAction label={expanded ? "Hide decisions" : `Review ${pattern.count} decisions`} onClick={onToggle} />
        <text style={{ color: colors.muted, fontSize: 11 }}>Decision: {pattern.decisionKey}</text>
      </div>
      {expanded ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 0, marginTop: 4, borderWidth: 1, borderColor: colors.line, backgroundColor: colors.panel }}>
          {pattern.occurrences.map((occurrence) => (
            <div key={occurrence.episodeId} style={{ padding: 14, borderBottomWidth: 1, borderColor: colors.line, display: "flex", flexDirection: "column", gap: 5 }}>
              <text style={{ color: colors.text, fontSize: 13, fontWeight: 650 }}>{occurrence.question}</text>
              <text style={{ color: colors.muted, fontSize: 12 }}>“{occurrence.reason}”</text>
              <text style={{ color: colors.muted, fontSize: 11 }}>
                {formatTime(occurrence.openedAt)} · {occurrence.hasMatureOutcomeEvidence ? "Mature outcome evidence attached" : "Outcome evidence pending"}
              </text>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function TextAction({ label, onClick }: { label: string; onClick(): void }) {
  return (
    <div onClick={onClick} style={{ alignSelf: "flex-start", paddingTop: 7, paddingBottom: 7, paddingLeft: 10, paddingRight: 10, borderRadius: 7, cursor: "pointer", backgroundColor: colors.panelRaised, hover: { backgroundColor: colors.accent } }}>
      <text style={{ color: colors.text, fontSize: 12, fontWeight: 650 }}>{label}</text>
    </div>
  );
}

function formatTime(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? "Recorded time unavailable" : date.toLocaleString();
}
