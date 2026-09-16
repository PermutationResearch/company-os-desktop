import { isServerFrame, type ClientFrame, type RpcMethod, type ServerFrame } from "./protocol.ts";

export interface WebSocketLike {
  readonly readyState: number;
  addEventListener(type: "open" | "message" | "error" | "close", listener: (event: any) => void): void;
  removeEventListener(type: "open" | "message" | "error" | "close", listener: (event: any) => void): void;
  send(data: string): void;
  close(code?: number, reason?: string): void;
}

export type WebSocketFactory = (url: string) => WebSocketLike;

interface PendingCall {
  kind: "call";
  resolve(value: unknown): void;
  reject(error: Error): void;
  timer: ReturnType<typeof setTimeout>;
}

interface PendingStream {
  kind: "stream";
  onItem(value: unknown): void;
  onError(error: Error): void;
}

type Pending = PendingCall | PendingStream;

const WS_OPEN = 1;

export class CompanyOsRpcClient {
  readonly #url: string;
  readonly #factory: WebSocketFactory;
  readonly #pending = new Map<number, Pending>();
  #socket: WebSocketLike | null = null;
  #nextId = 1;
  #connecting: Promise<void> | null = null;

  constructor(url: string, factory: WebSocketFactory = (target) => new WebSocket(target)) {
    const parsed = new URL(url);
    if (parsed.protocol !== "ws:" || !["127.0.0.1", "localhost", "[::1]", "::1"].includes(parsed.hostname)) {
      throw new Error("Company OS desktop RPC must use a loopback ws:// URL");
    }
    this.#url = parsed.toString();
    this.#factory = factory;
  }

  get url(): string {
    return this.#url;
  }

  async connect(timeoutMs = 5_000): Promise<void> {
    if (this.#socket?.readyState === WS_OPEN) return;
    if (this.#connecting) return this.#connecting;

    this.#connecting = new Promise<void>((resolve, reject) => {
      const socket = this.#factory(this.#url);
      this.#socket = socket;
      let settled = false;
      const finish = (error?: Error) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        socket.removeEventListener("open", onOpen);
        socket.removeEventListener("error", onError);
        if (error) reject(error);
        else resolve();
      };
      const onOpen = () => finish();
      const onError = () => finish(new Error("Company OS runtime could not be reached"));
      const timer = setTimeout(() => {
        socket.close(1000, "connection timeout");
        finish(new Error("Company OS runtime did not answer in time"));
      }, timeoutMs);

      socket.addEventListener("open", onOpen);
      socket.addEventListener("error", onError);
      socket.addEventListener("message", this.#onMessage);
      socket.addEventListener("close", this.#onClose);
    }).finally(() => {
      this.#connecting = null;
    });

    return this.#connecting;
  }

  async call<T>(method: RpcMethod, params: unknown = {}, timeoutMs = 10_000): Promise<T> {
    await this.connect();
    const id = this.#allocateId();
    const frame: ClientFrame = { id, method, params };
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        this.#send({ id, cancel: true });
        reject(new Error(`${method} did not answer in time`));
      }, timeoutMs);
      this.#pending.set(id, {
        kind: "call",
        resolve: (value) => resolve(value as T),
        reject,
        timer,
      });
      this.#send(frame);
    });
  }

  async subscribe<T>(
    method: RpcMethod,
    params: unknown,
    onItem: (item: T) => void,
    onError: (error: Error) => void,
  ): Promise<() => void> {
    await this.connect();
    const id = this.#allocateId();
    this.#pending.set(id, {
      kind: "stream",
      onItem: (value) => onItem(value as T),
      onError,
    });
    this.#send({ id, method, params });
    return () => {
      if (!this.#pending.delete(id)) return;
      this.#send({ id, cancel: true });
    };
  }

  close(): void {
    this.#socket?.close(1000, "client closed");
    this.#socket = null;
    this.#failPending(new Error("Company OS runtime connection closed"));
  }

  #allocateId(): number {
    const id = this.#nextId;
    this.#nextId = this.#nextId === Number.MAX_SAFE_INTEGER ? 1 : this.#nextId + 1;
    return id;
  }

  #send(frame: ClientFrame): void {
    if (!this.#socket || this.#socket.readyState !== WS_OPEN) {
      throw new Error("Company OS runtime connection is not open");
    }
    this.#socket.send(JSON.stringify(frame));
  }

  #onMessage = (event: { data?: unknown }) => {
    if (typeof event.data !== "string") return;
    let decoded: unknown;
    try {
      decoded = JSON.parse(event.data);
    } catch {
      return;
    }
    if (!isServerFrame(decoded)) return;
    this.#dispatch(decoded);
  };

  #onClose = () => {
    this.#socket = null;
    this.#failPending(new Error("Company OS runtime connection closed"));
  };

  #dispatch(frame: ServerFrame): void {
    const pending = this.#pending.get(frame.id);
    if (!pending) return;

    if (frame.err) {
      this.#pending.delete(frame.id);
      const error = new Error(frame.err);
      if (pending.kind === "call") {
        clearTimeout(pending.timer);
        pending.reject(error);
      } else {
        pending.onError(error);
      }
      return;
    }

    if (pending.kind === "call") {
      if (!("ok" in frame)) return;
      this.#pending.delete(frame.id);
      clearTimeout(pending.timer);
      pending.resolve(frame.ok);
      return;
    }

    if ("item" in frame) pending.onItem(frame.item);
    if (frame.done) this.#pending.delete(frame.id);
  }

  #failPending(error: Error): void {
    for (const pending of this.#pending.values()) {
      if (pending.kind === "call") {
        clearTimeout(pending.timer);
        pending.reject(error);
      } else {
        pending.onError(error);
      }
    }
    this.#pending.clear();
  }
}

export function defaultRpcUrl(): string {
  const configured = process.env.COMPANY_OS_DESKTOP_IPC_URL?.trim();
  return configured || "ws://127.0.0.1:27654";
}
