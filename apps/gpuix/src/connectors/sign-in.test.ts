import { describe, expect, it } from "vitest";
import { parseSignIn } from "./model.ts";
import { followSignIn, type SignInRpc } from "./sign-in.ts";

const waiting = parseSignIn({ status: "waiting", sessionId: "attempt-1", authorizationUrl: "https://accounts.google.com/o/oauth2/v2/auth", provider: "google" });
const immediate = async () => {};
function responses(values: unknown[], minimumTimeout = 0): SignInRpc {
  return { async call<T>(_method: string, _params: unknown, timeoutMs = 10_000): Promise<T> {
    if (timeoutMs < minimumTimeout) throw new Error("Sign-in response timed out while saving the approved account");
    if (!values.length) throw new Error("Polling continued after completion");
    return values.shift() as T;
  } };
}

describe("provider sign-in completion", () => {
  it("waits through saving until an approved account is durably saved", async () => {
    const client = responses([{ status: "saving" }, { status: "saved", accessVerified: true }], 80_000);
    const statuses: string[] = [];
    const result = await followSignIn(client, waiting, (value) => statuses.push(value.status), new AbortController().signal, immediate);
    expect(result.status).toBe("saved");
    expect(result.accessVerified).toBe(true);
    expect(statuses).toEqual(["saving", "saved"]);
  });
  it.each(["cancelled", "expired", "error"])("stops on %s without reporting consent saved", async (status) => {
    const result = await followSignIn(responses([{ status }]), waiting, () => {}, new AbortController().signal, immediate);
    expect(result.status).toBe(status);
    expect(result.accessVerified).toBe(false);
  });
  it("does not publish a late completion after the view stops following an attempt", async () => {
    const abort = new AbortController();
    const client: SignInRpc = { async call<T>() { abort.abort(); return { status: "saved", accessVerified: true } as T; } };
    const statuses: string[] = [];
    await followSignIn(client, waiting, (value) => statuses.push(value.status), abort.signal, immediate);
    expect(statuses).toEqual([]);
  });
  it("does not start polling or OAuth again for an already saved result", async () => {
    const saved = parseSignIn({ status: "saved", accessVerified: false });
    const result = await followSignIn(responses([]), saved, () => {}, new AbortController().signal, immediate);
    expect(result).toEqual(saved);
  });
});
