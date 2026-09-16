import { useEffect, useRef, useState } from "react";
import { Button, Copy, palette } from "../connectors/ui.tsx";
import type { CompanyOsRpcClient } from "../rpc/client.ts";
import { rpcMethods } from "../rpc/protocol.ts";
import { controlReadiness, parseComputerControlStatus, type ComputerControlStatus } from "./model.ts";

type State = { phase: "loading" } | { phase: "error"; message: string } | { phase: "ready"; status: ComputerControlStatus };

export function ComputerControl({ client }: { client: Pick<CompanyOsRpcClient, "call"> }) {
  const [state, setState] = useState<State>({ phase: "loading" });
  const [attempt, setAttempt] = useState(0);
  const pending = useRef(false);
  useEffect(() => {
    let active = true;
    pending.current = true;
    setState({ phase: "loading" });
    void client.call(rpcMethods.getCompanyDesktopControlStatus, {}).then((value) => {
      if (active) setState({ phase: "ready", status: parseComputerControlStatus(value) });
    }).catch((error: unknown) => {
      if (active) setState({ phase: "error", message: error instanceof Error ? error.message : "Computer-control status is unavailable" });
    }).finally(() => { if (active) pending.current = false; });
    return () => { active = false; };
  }, [client, attempt]);
  const status = state.phase === "ready" ? state.status : null;
  const readiness = status ? controlReadiness(status) : null;
  return <div style={{ maxWidth: 760, display: "flex", flexDirection: "column", gap: 20 }}>
    <div style={{ padding: 24, borderRadius: 14, backgroundColor: palette.panel, borderWidth: 1, borderColor: palette.line, display: "flex", flexDirection: "column", gap: 16 }}>
      <text style={{ color: readiness?.ready ? palette.accent : palette.text, fontSize: 22, fontWeight: 650 }}>{readiness?.title ?? (state.phase === "loading" ? "Checking this Mac…" : "Could not check computer access")}</text>
      <Copy muted>{readiness?.message ?? (state.phase === "error" ? state.message : "Reading the local controller and its macOS permissions.")}</Copy>
      {status ? <>
        <StatusRow label="Accessibility" value={status.native ? status.native.accessibility ? "Allowed" : "Permission needed" : "Not checked"} />
        <StatusRow label="Screen Recording" value={status.native ? status.native.screenRecording ? "Allowed" : "Permission needed" : "Not checked"} />
        <StatusRow label="Controller" value={status.adapter ? `${status.adapter.platform} · ${status.adapter.status}` : status.configured ? "Unavailable" : "Not configured"} />
        <StatusRow label="Allowed apps" value={status.allowedBundleIds.length ? status.allowedBundleIds.join(", ") : "None"} />
      </> : null}
      <div style={{ alignSelf: "flex-start" }}><Button testId="computer-control-refresh" disabled={state.phase === "loading"} onClick={() => { if (!pending.current) { pending.current = true; setAttempt((value) => value + 1); } }}>Refresh</Button></div>
    </div>
    <Copy muted>Computer tasks can focus apps, read visible controls, click, type, scroll, and press shortcuts. This page checks access without sending input to another app.</Copy>
    <Copy muted>To revoke access immediately, turn off the controller’s Accessibility permission in System Settings.</Copy>
  </div>;
}
function StatusRow({ label, value }: { label: string; value: string }) {
  return <div style={{ display: "flex", flexDirection: "column", gap: 4 }}><text style={{ color: palette.muted, fontSize: 12 }}>{label}</text><Copy>{value}</Copy></div>;
}
