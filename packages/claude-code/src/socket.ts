/**
 * The connector's side of the core's local socket (`docs/design/socket-protocol.md`, "The messages, as
 * built"): JSON-RPC 2.0 over a Unix socket, one message per line, no line over 4 MB either way (D-033).
 *
 * The packages `claude-code` and `openclaw` each have this file, the same in both, as each is installed on its own.
 *
 * The connector opens with a hello. Then the core sends `prompt`, `answer` and `control` requests, which
 * the connector answers with `{}` once it has handed them to the harness, or with a refusal; and the
 * connector sends the core `event` notifications (D-034, D-058), and a `send_file` request when the agent
 * sends a file to the chat (D-090).
 *
 * Nothing here writes what a message holds to a log (D-071).
 */

import { connect, type Socket } from "node:net";

/** The protocol the core speaks (D-020). */
export const PROTOCOL = "marmot.agent-control.v3";
/** The largest line either side may send (D-033). */
export const MAX_MESSAGE = 4 * 1024 * 1024;

/**
 * A message as one line, without its newline. A harness can cut a text in the middle of an emoji. `JSON.stringify` writes
 * such a half of a character as an escape (`\ud83d`), which the core cannot read, so it goes as a replacement character.
 */
function lineOf(message: unknown): string {
  // A backslash of a text is two here. Those are matched too, so that what follows them is not taken for an escape.
  return JSON.stringify(message).replace(/(\\\\)+|\\ud[0-9a-f]{3}/g, (found) => (found[1] === "\\" ? found : "\ufffd"));
}

/** The size of a notification's line in bytes, without its newline, as {@link CoreConnection.notify} writes it. */
export function notificationSize(method: string, params: unknown): number {
  return Buffer.byteLength(lineOf({ jsonrpc: "2.0", method, params }));
}

/**
 * The reasons a request may be refused (`crates/marmot-agent-driver`, `Reason`). Only the core refuses with
 * `not_allowed`: a file outside the folders the agent may send from (D-090).
 */
export type Reason =
  | "not_supported"
  | "busy"
  | "unknown_item"
  | "not_waiting"
  | "already_answered"
  | "nothing_to_do"
  | "invalid"
  | "failed"
  | "not_allowed";

const REASONS: ReadonlySet<string> = new Set<Reason>([
  "not_supported",
  "busy",
  "unknown_item",
  "not_waiting",
  "already_answered",
  "nothing_to_do",
  "invalid",
  "failed",
  "not_allowed",
]);

/** A request not taken. The detail is shown in the chat, to every member. */
export class Refusal extends Error {
  readonly reason: Reason;
  readonly detail: string | undefined;
  constructor(reason: Reason, detail?: string) {
    super(reason);
    this.reason = reason;
    this.detail = detail;
  }
}

/** The seven capability flags, every one, every time (D-058). */
export interface Capabilities {
  interrupt: boolean;
  mid_turn: "fold" | "restart" | "queue";
  sessions: "core" | "own";
  resume: boolean;
  approvals: boolean;
  files_in: "none" | "images" | "any";
  approval_commands: { command: string; counts: "start" | "anywhere" }[];
}

export interface Hello {
  connector: { name: string; version: string };
  harness: { name: string; version?: string };
  token: string;
  capabilities: Capabilities;
  /** The folder the harness works in when a chat chose none, for a harness a chat may move (D-101). */
  folder?: string;
}

/** What the core answered to the hello. */
export interface Welcome {
  core?: { version?: string };
  agent?: { name?: string };
}

/** Serves one request from the core. It resolves once the request is taken, and throws a {@link Refusal}. */
export type Serve = (method: string, params: Record<string, unknown>) => Promise<void>;

/** The hello's id. */
const HELLO = 1;

/** The hello was refused, with the code of the core's error, or the connection went before the core answered it. */
export class HelloRefused extends Error {
  readonly code: unknown;
  constructor(kind: string, code?: unknown) {
    super(kind);
    this.code = code;
  }
}

/**
 * One connection to the core. Requests from the core are served one at a time, in the order they came,
 * so a request is never taken before the one sent ahead of it.
 */
export class CoreConnection {
  private readonly socket: Socket;
  private buffer: Buffer[] = [];
  private buffered = 0;
  private tooLong = false;
  private serve: Serve = async () => {
    throw new Refusal("not_supported");
  };
  private queue: Promise<void> = Promise.resolve();
  /** The hello, while it waits for its answer. */
  private helloWaits: { resolve: (r: Welcome) => void; reject: (e: Error) => void } | undefined;
  /** The connector's other requests, each while it waits for the core's answer. */
  private readonly waits = new Map<number, { resolve: () => void; reject: (e: Refusal) => void }>();
  private nextId = HELLO + 1;
  private readonly closedPromise: Promise<void>;
  private closed = false;

  private constructor(socket: Socket) {
    this.socket = socket;
    this.closedPromise = new Promise((resolve) => {
      socket.on("close", () => {
        this.closed = true;
        this.helloWaits?.reject(new HelloRefused("the connection closed"));
        this.helloWaits = undefined;
        for (const w of this.waits.values()) w.reject(new Refusal("failed"));
        this.waits.clear();
        resolve();
      });
    });
    socket.on("error", () => socket.destroy());
    socket.on("data", (chunk: Buffer) => this.read(chunk));
  }

  /** Connects to the socket at `path`. */
  static open(path: string): Promise<CoreConnection> {
    return new Promise((resolve, reject) => {
      const socket = connect(path);
      const failed = (e: Error) => reject(e);
      socket.once("error", failed);
      socket.once("connect", () => {
        socket.off("error", failed);
        resolve(new CoreConnection(socket));
      });
    });
  }

  /** Resolves once the connection has closed, from either side. */
  get done(): Promise<void> {
    return this.closedPromise;
  }

  /** Gives the hello, and sets what serves the core's requests once it is taken. */
  hello(hello: Hello, serve: Serve): Promise<Welcome> {
    this.serve = serve;
    return new Promise((resolve, reject) => {
      this.helloWaits = { resolve, reject };
      if (!this.write({ jsonrpc: "2.0", id: HELLO, method: "hello", params: { protocol: PROTOCOL, ...hello } })) {
        this.helloWaits = undefined;
        reject(new HelloRefused("the hello could not be sent"));
      }
    });
  }

  /**
   * Sends the core a request, such as `send_file`, and resolves once the core has done it, or throws the
   * core's {@link Refusal}. One that cannot be sent, or that the connection's closing cuts off, fails.
   */
  request(method: string, params: unknown): Promise<void> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.waits.set(id, { resolve, reject });
      if (!this.write({ jsonrpc: "2.0", id, method, params })) {
        this.waits.delete(id);
        reject(new Refusal("failed"));
      }
    });
  }

  /** Sends a notification. One over the limit is not sent, and false says so. */
  notify(method: string, params: unknown): boolean {
    return this.write({ jsonrpc: "2.0", method, params });
  }

  close(): void {
    this.socket.end();
  }

  private write(message: unknown): boolean {
    if (this.closed) return false;
    const line = lineOf(message);
    if (Buffer.byteLength(line) > MAX_MESSAGE) return false;
    this.socket.write(line + "\n");
    return true;
  }

  /** Splits what arrives into lines. A line over the limit is passed over as it arrives, unheld. */
  private read(chunk: Buffer): void {
    let rest = chunk;
    for (;;) {
      const at = rest.indexOf(0x0a);
      const part = at === -1 ? rest : rest.subarray(0, at);
      if (!this.tooLong) {
        if (this.buffered + part.length > MAX_MESSAGE) {
          this.tooLong = true;
          this.buffer = [];
          this.buffered = 0;
        } else {
          this.buffer.push(part);
          this.buffered += part.length;
        }
      }
      if (at === -1) return;
      const line = Buffer.concat(this.buffer).toString("utf8");
      const skip = this.tooLong;
      this.buffer = [];
      this.buffered = 0;
      this.tooLong = false;
      if (!skip) this.message(line);
      rest = rest.subarray(at + 1);
    }
  }

  private message(line: string): void {
    if (line.trim() === "") return;
    let m: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(line);
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return;
      m = parsed as Record<string, unknown>;
    } catch {
      return;
    }
    if (m["jsonrpc"] !== "2.0") return;
    const id = m["id"];
    const method = m["method"];
    if (typeof method === "string") {
      if (id === undefined || id === null) return; // The core sends the connector no notifications.
      const params = m["params"];
      const p = typeof params === "object" && params !== null && !Array.isArray(params) ? params : {};
      this.queue = this.queue.then(() => this.answer(id, method, p as Record<string, unknown>));
      return;
    }
    const waiting = typeof id === "number" ? this.waits.get(id) : undefined;
    if (waiting !== undefined) {
      this.waits.delete(id as number);
      if ("result" in m && !("error" in m)) return waiting.resolve();
      const data = m["error"] !== null && typeof m["error"] === "object" ? (m["error"] as Record<string, unknown>)["data"] : undefined;
      const d = data !== null && typeof data === "object" ? (data as Record<string, unknown>) : {};
      const reason = typeof d["reason"] === "string" && REASONS.has(d["reason"]) ? (d["reason"] as Reason) : "failed";
      return waiting.reject(new Refusal(reason, typeof d["detail"] === "string" ? d["detail"] : undefined));
    }
    const w = this.helloWaits;
    if (id === HELLO && w !== undefined) {
      this.helloWaits = undefined;
      if ("result" in m && !("error" in m)) w.resolve(m["result"] as Welcome);
      else w.reject(new HelloRefused("the core refused the hello", (m["error"] as { code?: unknown } | null | undefined)?.code));
    }
  }

  private async answer(id: unknown, method: string, params: Record<string, unknown>): Promise<void> {
    try {
      await this.serve(method, params);
      this.write({ jsonrpc: "2.0", id, result: {} });
    } catch (e) {
      const refusal = e instanceof Refusal ? e : new Refusal("failed");
      const data: Record<string, unknown> = { reason: refusal.reason };
      if (refusal.detail !== undefined) data["detail"] = refusal.detail;
      this.write({ jsonrpc: "2.0", id, error: { code: -32000, message: refusal.reason, data } });
    }
  }
}
