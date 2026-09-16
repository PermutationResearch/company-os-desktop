import { describe, expect, it } from "vitest";
import { controlReadiness, parseComputerControlStatus } from "./model.ts";

const fixture = () => ({ schema: "hsm.company_os.desktop_local_status.v1", configured: true, authorized_for_principal: true, allowed_bundle_ids: ["com.apple.TextEdit"], native: { status: "healthy", permissions: { accessibility: true, screen_recording: true } } });
describe("computer access readiness", () => {
  it.each([false, undefined])("refuses ready when account authority is %s", (authority) => {
    const state = controlReadiness(parseComputerControlStatus({ ...fixture(), authorized_for_principal: authority }));
    expect(state.ready).toBe(false);
    expect(state.title).toBe("This account is not allowed to control this Mac");
  });
  it("requires both macOS permissions before reporting ready", () => {
    const value = fixture();
    value.native.permissions.accessibility = false;
    expect(controlReadiness(parseComputerControlStatus(value)).title).toBe("macOS permission needed");
  });
  it("keeps helper failures unavailable even with previously granted permissions", () => {
    expect(controlReadiness(parseComputerControlStatus({ ...fixture(), error: "Controller stopped" })).ready).toBe(false);
  });
  it("honors the stop control even with healthy macOS access", () => {
    expect(controlReadiness(parseComputerControlStatus({ ...fixture(), stopped: true })).title).toBe("Computer control is stopped");
  });
  it("requires an app allowlist before reporting ready", () => {
    expect(controlReadiness(parseComputerControlStatus({ ...fixture(), allowed_bundle_ids: [] })).title).toBe("Choose apps to allow");
  });
  it("reports unconfigured state without claiming permissions", () => {
    const status = parseComputerControlStatus({ schema: fixture().schema, configured: false });
    expect(status.native).toBeNull();
    expect(controlReadiness(status).title).toBe("Computer control is not enabled");
  });
  it("reports verified local access while retaining runtime authorization", () => {
    const state = controlReadiness(parseComputerControlStatus(fixture()));
    expect(state.ready).toBe(true);
    expect(state.message).toContain("Company OS authorization");
  });
  it("rejects incomplete permission evidence", () => {
    expect(() => parseComputerControlStatus({ ...fixture(), native: { status: "healthy", permissions: { accessibility: true } } })).toThrow("permissions");
  });
});
