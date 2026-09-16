import { rpcMethods } from "../rpc/protocol.ts";
import { parseSignIn, type SignIn } from "./model.ts";

export interface SignInRpc {
  call<T>(method: string, params: unknown, timeoutMs?: number): Promise<T>;
}

export function waitForPoll(signal: AbortSignal, milliseconds = 1_500): Promise<void> {
  return new Promise((resolve, reject) => {
    const stop = () => { clearTimeout(timer); reject(new Error("Sign-in view closed")); };
    const timer = setTimeout(() => { signal.removeEventListener("abort", stop); resolve(); }, milliseconds);
    if (signal.aborted) stop();
    else signal.addEventListener("abort", stop, { once: true });
  });
}

/** One joined loop owns completion. The engine validates the URL, handles the
 * callback, and saves credentials; the desktop only opens the browser and polls. */
export async function followSignIn(
  client: SignInRpc,
  initial: SignIn,
  onStatus: (status: SignIn) => void,
  signal: AbortSignal,
  wait: (signal: AbortSignal) => Promise<void> = waitForPoll,
): Promise<SignIn> {
  let result = initial;
  const sessionId = initial.sessionId;
  while (!signal.aborted && (result.status === "waiting" || result.status === "saving")) {
    if (!sessionId) throw new Error("Sign-in did not return a session. Try connecting again.");
    await wait(signal);
    if (signal.aborted) break;
    // The engine joins token exchange, identity lookup and access verification (80s).
    result = parseSignIn(await client.call(rpcMethods.readCompanyConnectorSignIn, { sessionId }, 90_000));
    if (!signal.aborted) onStatus(result);
  }
  return result;
}

export async function openProviderApproval(url: string): Promise<void> {
  const parsed = new URL(url);
  if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
    throw new Error("Company OS returned an invalid provider approval URL.");
  }
  const process = Bun.spawn(["open", url], { stdout: "ignore", stderr: "ignore" });
  if (await process.exited !== 0) throw new Error("Could not open your browser. Cancel and try Connect again.");
}
