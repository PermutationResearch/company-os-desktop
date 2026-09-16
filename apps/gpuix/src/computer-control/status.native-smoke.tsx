/** Native public UI fixture: no host input or permissions are changed. */
import { createTestRoot } from "@gpuix/react/testing";
import { ComputerControl } from "./status.tsx";
import type { CompanyOsRpcClient } from "../rpc/client.ts";
import { rpcMethods } from "../rpc/protocol.ts";
let calls = 0;
const client = { async call(method: string, params: unknown) {
  if (method !== rpcMethods.getCompanyDesktopControlStatus || JSON.stringify(params) !== "{}") throw new Error("Unexpected RPC");
  calls++;
  if (calls === 1) return { schema: "hsm.company_os.desktop_local_status.v1", configured: false };
  return { schema: "hsm.company_os.desktop_local_status.v1", configured: true, authorized_for_principal: true, allowed_bundle_ids: ["com.apple.TextEdit"], native: { status: "healthy", permissions: { accessibility: true, screen_recording: true } } };
} } as CompanyOsRpcClient;
const view = createTestRoot({ width: 900, height: 800 });
async function until(text: string) {
  for (let tick = 0; tick < 100; tick++) {
    await new Promise((resolve) => setTimeout(resolve, 20));
    view.renderer.flush();
    if (view.renderer.findByText(text)) return;
  }
  throw new Error(`Did not render: ${text}`);
}
try {
  view.render(<div style={{ width: "100%", height: "100%", padding: 24 }}><ComputerControl client={client} /></div>);
  await until("Computer control is not enabled");
  const refresh = view.renderer.findByTestId("computer-control-refresh");
  if (!refresh) throw new Error("Refresh missing");
  view.renderer.nativeSimulateKeystrokes(refresh.id, "enter");
  await until("Mac access is ready");
  if (!view.renderer.findByText("com.apple.TextEdit") || calls !== 2) throw new Error("Refresh did not show newly verified app access");
  console.log(JSON.stringify({ ok: true, native: view.renderer.hasNative, keyboardRefresh: true, configuredTransition: true, calls }));
} finally { view.unmount(); }
