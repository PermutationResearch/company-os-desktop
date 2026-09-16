export interface ComputerControlStatus {
  configured: boolean;
  authorizedForPrincipal: boolean;
  stopped: boolean;
  allowedBundleIds: string[];
  adapter: { id: string; platform: string; status: string } | null;
  native: { status: string; accessibility: boolean; screenRecording: boolean } | null;
  error: string | null;
}

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Invalid computer-control status");
  return value as Record<string, unknown>;
}
function string(value: unknown): string {
  if (typeof value !== "string" || !value.trim()) throw new Error("Incomplete computer-control status");
  return value;
}
function boolean(value: unknown): boolean {
  if (typeof value !== "boolean") throw new Error("Incomplete computer-control permissions");
  return value;
}
export function parseComputerControlStatus(value: unknown): ComputerControlStatus {
  const row = record(value);
  if (row.schema !== "hsm.company_os.desktop_local_status.v1") throw new Error("Unsupported computer-control status");
  const allowed = row.allowed_bundle_ids ?? [];
  if (!Array.isArray(allowed) || !allowed.every((id) => typeof id === "string")) throw new Error("Invalid allowed apps");
  const adapter = row.adapter == null ? null : record(row.adapter);
  const native = row.native == null ? null : record(row.native);
  const permissions = native ? record(native.permissions) : null;
  return {
    configured: boolean(row.configured),
    authorizedForPrincipal: row.authorized_for_principal == null ? false : boolean(row.authorized_for_principal),
    stopped: row.stopped == null ? false : boolean(row.stopped),
    allowedBundleIds: allowed,
    adapter: adapter ? { id: string(adapter.adapter_id), platform: string(adapter.platform), status: string(adapter.status) } : null,
    native: native && permissions ? { status: string(native.status), accessibility: boolean(permissions.accessibility), screenRecording: boolean(permissions.screen_recording) } : null,
    error: row.error == null ? null : string(row.error),
  };
}

export function controlReadiness(status: ComputerControlStatus): { title: string; message: string; ready: boolean } {
  if (!status.configured) return { title: "Computer control is not enabled", message: "Enable the local controller, authorize this Company OS account for this Mac, and choose which apps it may use. Then refresh to check macOS permissions.", ready: false };
  if (status.stopped) return { title: "Computer control is stopped", message: "Input is disabled by the local stop control. Resume computer control on this Mac when you want agents to use the allowed apps again.", ready: false };
  if (!status.authorizedForPrincipal) return { title: "This account is not allowed to control this Mac", message: "The local controller must be bound to your authenticated Company OS account. Ask the person who configured this Mac to authorize your account, then refresh.", ready: false };
  if (status.error || !status.native) return { title: "Controller unavailable", message: status.error ?? "The local controller has not reported its permissions. Refresh to check again.", ready: false };
  if (!status.native.accessibility || !status.native.screenRecording) return { title: "macOS permission needed", message: "In System Settings → Privacy & Security, allow Accessibility and Screen Recording for the local controller. Restart the controller if macOS requests it, then refresh.", ready: false };
  if (status.allowedBundleIds.length === 0) return { title: "Choose apps to allow", message: "No apps are allowed yet. Choose allowed apps in the local controller configuration before running a computer task.", ready: false };
  if (status.native.status !== "healthy") return { title: "Controller needs attention", message: "The local controller has not reported a healthy connection. Refresh after checking its setup.", ready: false };
  return { title: "Mac access is ready", message: "The controller can read and interact with the allowed apps. Agent actions still require Company OS authorization.", ready: true };
}
