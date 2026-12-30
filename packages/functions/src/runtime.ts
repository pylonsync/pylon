/**
 * Function runtime — the Bun process that loads and executes TypeScript functions.
 *
 * Protocol: NDJSON over stdin/stdout.
 *
 * Usage:
 *   bun run packages/functions/src/runtime.ts ./functions
 *
 * Design:
 * - A single reader consumes lines from stdin and dispatches by message type.
 * - Incoming `call` messages launch a handler.
 * - Incoming `result` messages resolve a pending RPC keyed by call_id.
 * - Each call's handler has at most ONE outstanding RPC at a time (it awaits
 *   each ctx.db / ctx.scheduler / ctx.runMutation call), so the map never
 *   needs to queue multiple RPCs per call_id.
 */

import { RPC_TIMEOUT_MS, rpcTimeoutForFunction } from "./rpc-timeout";
import { EXTERNAL_URL_MAX_TTL_SECS, SIGNED_URL_MAX_TTL_SECS, fileUrlTtl } from "./file-url-ttl";
import { createLineSplitter } from "./ndjson-lines";
import type {
  DbReader,
  DbWriter,
  EmailAttachment,
  EmailOptions,
  EmailSender,
  Files,
  FileInfo,
  ActionFiles,
  Crdt,
  StoredFile,
  Shards,
  ShardInfo,
  Services,
  ServiceFetchInit,
  ShardTransfer,
  Stream,
  Scheduler,
  Llm,
  LlmCompleteRequest,
  LlmCompleteResponse,
  LlmStreamEvent,
  Rooms,
  Workflows,
  WorkflowRunSummary,
  Audit,
  AuditEntry,
  ApiKeys,
  Connections,
  Domains,
  TenantDomainResult,
  DomainAvailability,
  RegisterDomainOptions,
  RegisteredDomainResult,
  QueryCtx,
  MutationCtx,
  ActionCtx,
  FnDefinition,
  AuthInfo,
  ProviderToken,
  VerifiedOidcToken,
} from "./types";
import { normalizeAuthClaims } from "./auth";
import { AGENT_INVOCATION, isAgentDefinition } from "./agent";
import { makeRequireMember } from "./member";
import { isBuiltResponse, response } from "./response";
import { isDevMode } from "./ssr-runtime";
import { errorDigest, hasPublicMessage, hiddenErrorText, hostError } from "./error-text";
import { validateArgs } from "./validators";
import { serverBundle } from "./server-bundle";
import { fenceStdout, writeFrame } from "./stdout-fence";
import { readdirSync } from "fs";
import { join, basename, resolve } from "path";
import { pathToFileURL } from "url";

// Bun runtime globals this process uses. The runtime executes under Bun, but
// consuming apps type-check this source under node/DOM where the `Bun` global
// is absent — so declare the surface we touch (mirrors the ambient in
// ssr-client-bundler.ts). Keeps `tsc` clean in a scaffolded app.
declare const Bun: {
  stdin: { stream(): ReadableStream<Uint8Array> };
};

// ---------------------------------------------------------------------------
// Protocol types
// ---------------------------------------------------------------------------

interface CallMessage {
  type: "call";
  call_id: string;
  fn_name: string;
  fn_type: "query" | "mutation" | "action";
  args: Record<string, unknown>;
  auth: AuthInfo;
  /** Present only when server code started this call with
   *  `ctx.agents.run`; the host sets it, never a client. */
  agent?: { context?: Record<string, unknown> | null };
}

interface ResultMessage {
  type: "result";
  call_id: string;
  data?: unknown;
  error?: { code: string; message: string };
}

// ---------------------------------------------------------------------------
// Send
// ---------------------------------------------------------------------------

function send(msg: Record<string, unknown>): void {
  writeFrame(wellFormed(JSON.stringify(msg)));
}

/**
 * Replace each half of a broken surrogate pair with U+FFFD, as every UTF-8
 * encoder does. `JSON.stringify` writes such a half as a `\ud8xx` escape,
 * which the host's parser refuses. An escaped backslash is matched first, so
 * the text `\ud800` that an app wrote itself stays as it is.
 *
 * Throws when this makes two keys of one object the same: the host would keep
 * only one of the two values.
 */
function wellFormed(json: string): string {
  if (!json.includes("\\ud")) return json;
  const fixed = replaceHalfPairs(json);
  if (fixed !== json) refuseEqualKeys(JSON.parse(json));
  return fixed;
}

function replaceHalfPairs(json: string): string {
  return json.replace(/\\\\|\\ud[89a-f][0-9a-f]{2}/g, (m) => (m === "\\\\" ? m : "\ufffd"));
}

/** Loops, so a deeply nested value does not fill the stack. */
function refuseEqualKeys(root: unknown): void {
  const rest = [root];
  while (rest.length > 0) {
    const value = rest.pop();
    if (typeof value !== "object" || value === null) continue;
    const children = Object.values(value);
    for (const child of children) rest.push(child);
    if (Array.isArray(value)) continue;
    const keys = new Set(Object.keys(value).map((key) => replaceHalfPairs(JSON.stringify(key))));
    if (keys.size < children.length) {
      throw Object.assign(
        new Error("Two keys of an object differ only in broken characters (half of a surrogate pair)."),
        { code: "VALUE_NOT_READABLE" },
      );
    }
  }
}

// ---------------------------------------------------------------------------
// Single reader + dispatcher
// ---------------------------------------------------------------------------

/**
 * Pending RPCs, keyed by op_id. Each request has its own id and the host puts
 * it on the reply, so a reply settles its own request or nothing: concurrent
 * requests of one handler stay apart, and a reply that arrives after its
 * request timed out is dropped.
 */
const pendingRpcs = new Map<
  string,
  {
    resolve: (data: unknown) => void;
    reject: (err: Error) => void;
    timeout: ReturnType<typeof setTimeout>;
    /** The type of the request. */
    request: string;
  }
>();

/**
 * Event sinks for in-flight streaming RPCs, keyed by op_id. Separate
 * from `pendingRpcs` because these fire many times and never settle
 * the promise — the terminal `result` message does that.
 */
const streamSinks = new Map<string, (event: unknown) => void>();

/**
 * Calls the host cancelled (idle-timeout exceeded), keyed by call_id →
 * reason. The host stops listening the moment it sends `cancel` — its
 * demux route is gone — so the goals here are to stop the handler from
 * doing further work, not to answer:
 *   - the call's AbortController fires (ctx.signal → fetch/LLM SDKs stop),
 *   - its in-flight RPC promises reject,
 *   - its FUTURE RPCs throw CALL_CANCELLED (this is what actually stops
 *     a typical handler at its next ctx.db/ctx.scheduler touch),
 *   - its return/error frames are suppressed (the host would drop them
 *     as unknown-route frames anyway; suppressing skips the wasted send).
 * Entries expire after CANCEL_TOMBSTONE_MS so a late cancel for an
 * already-finished call can't leak forever.
 */
const cancelledCalls = new Map<string, string>();
const callAborts = new Map<string, AbortController>();
const CANCEL_TOMBSTONE_MS = 5 * 60_000;

function cancelledError(callId: string): Error {
  const reason = cancelledCalls.get(callId) ?? "cancelled by host";
  const err = new Error(`call cancelled by host: ${reason}`);
  (err as { code?: string }).code = "CALL_CANCELLED";
  return err;
}

/** Throw when the host has cancelled this call — RPC entry gate. */
function throwIfCancelled(callId: string): void {
  if (cancelledCalls.has(callId)) throw cancelledError(callId);
  if (outOfSyncCalls.has(callId)) {
    const err = new Error("An earlier request of this call got no reply in time");
    (err as { code?: string }).code = "RPC_OUT_OF_SYNC";
    throw err;
  }
}

/**
 * True when the host puts the op_id on every reply. A host from before that
 * leaves it out for the requests of {@link rpc}.
 */
const HOST_ECHOES_OP_IDS = process.env.PYLON_RPC_OP_IDS === "1";

/** The request of {@link rpc} that waits for its reply, per call. */
const currentRpc = new Map<string, string>();

/**
 * Calls that gave up on a request to a host that leaves out op ids. Its late
 * reply would look like the reply to the next request, so the call sends no
 * more requests.
 */
const outOfSyncCalls = new Set<string>();

function markOutOfSync(callId: string): void {
  if (HOST_ECHOES_OP_IDS) return;
  outOfSyncCalls.add(callId);
  setTimeout(() => outOfSyncCalls.delete(callId), CANCEL_TOMBSTONE_MS).unref?.();
}

let opSeq = 0;
function nextOpId(callId: string): string {
  opSeq += 1;
  return `${callId}#${opSeq}`;
}

/** The RPC safety net of calls whose function declares a `timeout`. */
const callRpcTimeouts = new Map<string, number>();

/** How long one RPC of `callId` may wait for its reply, in ms. */
function rpcTimeoutFor(callId: string): number {
  return callRpcTimeouts.get(callId) ?? RPC_TIMEOUT_MS;
}

async function readerLoop(): Promise<void> {
  const reader = Bun.stdin.stream().getReader();
  const lines = createLineSplitter(dispatch);

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    lines.push(value);
  }
  lines.end();

  // stdin closed — the host is gone. Reject every pending RPC so awaiting
  // handlers unwind instead of hanging and keeping the Bun process alive
  // forever. Clearing timers avoids keeping the event loop ticking either.
  for (const [callId, pending] of pendingRpcs) {
    clearTimeout(pending.timeout);
    pending.reject(
      new Error(`host disconnected before reply (call_id=${callId})`),
    );
  }
  pendingRpcs.clear();
}

function dispatch(line: string): void {
  let msg: { type: string } & Record<string, unknown>;
  try {
    msg = JSON.parse(line);
  } catch {
    return;
  }

  if (msg.type === "call") {
    // Launch handler; errors are reported back via the protocol, not thrown.
    handleCall(msg as unknown as CallMessage).catch((err) => {
      send({
        type: "error",
        call_id: (msg as unknown as CallMessage).call_id,
        code: "HANDLER_CRASH",
        message: err?.message || String(err),
      });
    });
  } else if (msg.type === "render_route") {
    // SSR dispatch — file-based page render. Lazy-imported so
    // projects without SSR routes don't pay the react-dom cost on
    // startup. handleRenderRoute manages its own error frames; we
    // still catch here so a bare throw can't kill the runtime.
    import("./ssr-runtime")
      .then((mod) =>
        mod.handleRenderRoute(
          msg as unknown as Parameters<typeof mod.handleRenderRoute>[0],
          send,
        ),
      )
      .catch((err) => {
        const devMode =
          process.env.PYLON_DEV_MODE === "1" ||
          process.env.PYLON_DEV_MODE === "true";
        send({
          type: "error",
          call_id: (msg as unknown as { call_id: string }).call_id,
          code: "SSR_RUNTIME_CRASH",
          // Dev: full stack for the host's error overlay. Prod: message only.
          message:
            (devMode && err?.stack ? String(err.stack) : err?.message) ||
            String(err),
        });
      });
  } else if (msg.type === "handle_form") {
    // route.ts form/method handler (#276) — lazy-imported like SSR so
    // projects without route handlers pay nothing on startup.
    import("./ssr-form-runtime")
      .then((mod) =>
        mod.handleForm(
          msg as unknown as Parameters<typeof mod.handleForm>[0],
          send,
        ),
      )
      .catch((err) => {
        send({
          type: "error",
          call_id: (msg as unknown as { call_id: string }).call_id,
          code: "SSR_FORM_RUNTIME_CRASH",
          message: err?.message || String(err),
        });
      });
  } else if (msg.type === "bundle_client") {
    // Hydration — build the client-side bundle once and report
    // the path back. Lazy-imported for the same reason as SSR.
    import("./ssr-client-bundler")
      .then((mod) =>
        mod.handleBundleClient(
          msg as unknown as Parameters<typeof mod.handleBundleClient>[0],
          send,
        ),
      )
      .catch((err) => {
        send({
          type: "bundle_client_result",
          call_id: (msg as unknown as { call_id: string }).call_id,
          path: "",
          error: err?.message || String(err),
        });
      });
  } else if (msg.type === "ping") {
    // The host asks whether this event loop still turns.
    send({ type: "pong" });
  } else if (msg.type === "cancel") {
    // Host cancelled one call (idle timeout). See cancelledCalls above.
    const c = msg as unknown as { call_id: string; reason?: string };
    cancelledCalls.set(c.call_id, c.reason ?? "cancelled by host");
    setTimeout(() => cancelledCalls.delete(c.call_id), CANCEL_TOMBSTONE_MS);
    callAborts.get(c.call_id)?.abort(cancelledError(c.call_id));
    for (const [key, pending] of pendingRpcs) {
      if (key === c.call_id || key.startsWith(`${c.call_id}#`)) {
        pendingRpcs.delete(key);
        streamSinks.delete(key);
        clearTimeout(pending.timeout);
        pending.reject(cancelledError(c.call_id));
      }
    }
    console.error(
      `[functions] host cancelled call ${c.call_id}: ${c.reason ?? "(no reason)"}`,
    );
  } else if (msg.type === "llm_event" || msg.type === "services_event") {
    const ev = msg as unknown as {
      call_id: string;
      op_id?: string;
      event: unknown;
    };
    const sink = streamSinks.get(ev.op_id ?? ev.call_id);
    if (sink) sink(ev.event);
  } else if (msg.type === "result") {
    const res = msg as unknown as ResultMessage & { op_id?: string };
    // A reply without an op_id comes from an older host. It answers the
    // call's waiting `rpc()` request. When there is none, it settles the
    // call's single pending request (a files_op on a host before 0.22.96),
    // or nothing when several wait.
    let key = res.op_id ?? currentRpc.get(res.call_id) ?? res.call_id;
    let pending = pendingRpcs.get(key);
    if (!pending && res.op_id == null && !outOfSyncCalls.has(res.call_id)) {
      const prefix = `${res.call_id}#`;
      let matchedKey: string | undefined;
      let count = 0;
      for (const k of pendingRpcs.keys()) {
        if (k.startsWith(prefix) && !streamSinks.has(k)) {
          matchedKey = k;
          count += 1;
          if (count > 1) break;
        }
      }
      if (count === 1 && matchedKey !== undefined) {
        key = matchedKey;
        pending = pendingRpcs.get(key);
      }
    }
    if (!pending) return;
    pendingRpcs.delete(key);
    clearTimeout(pending.timeout);
    if (res.error) {
      pending.reject(hostError(pending.request, res.error.code, res.error.message));
    } else {
      pending.resolve(res.data);
    }
  }
}

/** Send one request of a call. */
function sendRequest(callId: string, opId: string, msg: Record<string, unknown>): void {
  try {
    // The ids come first, so the host finds them in a frame it cannot read.
    send({ type: msg.type, call_id: callId, op_id: opId, ...msg });
  } catch (err) {
    // Nothing was sent, so no reply comes.
    const pending = pendingRpcs.get(opId);
    pendingRpcs.delete(opId);
    clearTimeout(pending?.timeout);
    pending?.reject(err as Error);
  }
}

/**
 * RPC for DB operations: mints a per-op id so two concurrent DB ops from
 * the same handler can be in flight at once without colliding. The host
 * echoes `op_id` back in the `result` reply, which the dispatcher uses
 * to route the resolution.
 */
function rpcDb(
  callId: string,
  msg: Record<string, unknown>,
): Promise<unknown> {
  throwIfCancelled(callId);
  const opId = nextOpId(callId);
  const limit = rpcTimeoutFor(callId);
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      if (pendingRpcs.has(opId)) {
        pendingRpcs.delete(opId);
        reject(
          new Error(
            `RPC timed out after ${limit}ms (call_id=${callId} op_id=${opId})`,
          ),
        );
      }
    }, limit);
    pendingRpcs.set(opId, { resolve, reject, timeout, request: String(msg.type) });
    sendRequest(callId, opId, msg);
  });
}

/**
 * RPC that receives interim events before its terminal reply
 * (`ctx.llm.stream`). Mints an op_id like {@link rpcDb}, and also
 * registers an event sink the dispatcher routes `llm_event` messages
 * to. The promise resolves only on the final `result`.
 *
 * Each event RESTARTS the idle timeout: a stream that keeps producing
 * is alive, however long it runs in total, while one whose provider
 * goes silent still trips the safety net. The host's own call deadline
 * remains the real upper bound.
 *
 * When `signal` aborts, the promise rejects with `LLM_CANCELLED` at
 * once and an `llm_cancel` frame tells the host to drop the provider
 * request. Events and the result that arrive after that are ignored.
 *
 * `ctx.services` uses the same path (`kind: "services"`): its events are
 * `services_event` frames, its cancel frame is `services_cancel`, and an
 * abort rejects with `SERVICE_REQUEST_CANCELLED`.
 */
function rpcStreaming(
  callId: string,
  msg: Record<string, unknown>,
  onEvent: (event: unknown) => void,
  signal?: AbortSignal,
  kind: "llm" | "services" = "llm",
): Promise<unknown> {
  const cancelFrame = kind === "llm" ? "llm_cancel" : "services_cancel";
  const streamCancelledError =
    kind === "llm" ? llmCancelledError : serviceCancelledError;
  throwIfCancelled(callId);
  if (signal?.aborted) return Promise.reject(streamCancelledError(signal));
  const opId = nextOpId(callId);
  const limit = rpcTimeoutFor(callId);
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      const pending = pendingRpcs.get(opId);
      if (!pending) return;
      pendingRpcs.delete(opId);
      streamSinks.delete(opId);
      clearTimeout(pending.timeout);
      send({ type: cancelFrame, call_id: callId, op_id: opId });
      reject(streamCancelledError(signal));
    };
    const fail = () => {
      if (pendingRpcs.has(opId)) {
        pendingRpcs.delete(opId);
        streamSinks.delete(opId);
        signal?.removeEventListener("abort", onAbort);
        // Nothing waits for this stream any more; stop the provider.
        send({ type: cancelFrame, call_id: callId, op_id: opId });
        reject(
          new Error(
            `RPC timed out after ${limit}ms with no stream activity (call_id=${callId} op_id=${opId})`,
          ),
        );
      }
    };
    const entry = {
      resolve: (data: unknown) => {
        streamSinks.delete(opId);
        signal?.removeEventListener("abort", onAbort);
        resolve(data);
      },
      reject: (err: Error) => {
        streamSinks.delete(opId);
        signal?.removeEventListener("abort", onAbort);
        reject(err);
      },
      timeout: setTimeout(fail, limit),
      request: String(msg.type),
    };
    signal?.addEventListener("abort", onAbort, { once: true });
    pendingRpcs.set(opId, entry);
    streamSinks.set(opId, (event) => {
      clearTimeout(entry.timeout);
      entry.timeout = setTimeout(fail, limit);
      // A throwing sink must not abandon the pending RPC — the host is
      // still going to send a terminal result, and swallowing here
      // keeps the handler's own error the one that surfaces.
      try {
        onEvent(event);
      } catch {
        /* handler-side callback error; the stream continues */
      }
    });
    sendRequest(callId, opId, msg);
  });
}

function serviceCancelledError(signal?: AbortSignal): Error {
  const reason = signal?.reason;
  let detail = "";
  if (reason instanceof Error) detail = reason.message;
  else if (reason) detail = String(reason);
  const err = new Error(
    detail
      ? `the request to the service was cancelled: ${detail}`
      : "the request to the service was cancelled",
  );
  (err as { code?: string }).code = "SERVICE_REQUEST_CANCELLED";
  return err;
}

function llmCancelledError(signal?: AbortSignal): Error {
  const reason = signal?.reason;
  const detail =
    reason instanceof Error ? reason.message : reason ? String(reason) : "";
  const err = new Error(
    detail ? `ctx.llm.stream was cancelled: ${detail}` : "ctx.llm.stream was cancelled",
  );
  (err as { code?: string }).code = "LLM_CANCELLED";
  return err;
}

/**
 * Tail of the in-order queue of {@link rpc} requests, per call.
 * See {@link rpc} for why these serialize.
 */
const rpcQueues = new Map<string, Promise<unknown>>();

/**
 * RPC for non-db requests (scheduler.runAfter, elevate, email, nested
 * function calls, etc.). Requests QUEUE: each one waits for the previous
 * request on the same call_id to settle, then sends. The host drains a
 * per-call channel strictly in order, so wire order == call order.
 *
 * This is what makes an un-awaited `ctx.auth.elevate(...)` followed by
 * `ctx.scheduler.runAfter(...)` behave correctly: the elevate frame is
 * sent (and replied to) before the schedule frame goes out, so the
 * host-side admin flag is already set when the schedule arm reads it.
 * `Promise.all` over these ctx calls serializes for the same reason.
 *
 * The timeout starts when the frame is actually SENT, not while the
 * request is queued behind a predecessor, and each request chains on
 * the predecessor's SETTLEMENT — a rejected predecessor doesn't poison
 * the rest of the queue.
 */
function rpc(callId: string, msg: Record<string, unknown>): Promise<unknown> {
  throwIfCancelled(callId);
  const prev = rpcQueues.get(callId) ?? Promise.resolve();
  const run = prev
    .then(
      () => undefined,
      () => undefined,
    )
    .then(
      () =>
        new Promise((resolve, reject) => {
          // The call can be cancelled while its request waits in the queue.
          throwIfCancelled(callId);
          const opId = nextOpId(callId);
          const limit = rpcTimeoutFor(callId);
          const timeout = setTimeout(() => {
            if (pendingRpcs.delete(opId)) {
              markOutOfSync(callId);
              reject(
                new Error(
                  `RPC timed out after ${limit}ms (call_id=${callId} op_id=${opId})`,
                ),
              );
            }
          }, limit);
          pendingRpcs.set(opId, { resolve, reject, timeout, request: String(msg.type) });
          currentRpc.set(callId, opId);
          sendRequest(callId, opId, msg);
        }),
    )
    .finally(() => currentRpc.delete(callId));
  rpcQueues.set(callId, run);
  // Drop the queue entry once this tail settles (if nothing chained
  // after it) so the map doesn't hold one entry per call_id forever.
  run.then(
    () => {
      if (rpcQueues.get(callId) === run) rpcQueues.delete(callId);
    },
    () => {
      if (rpcQueues.get(callId) === run) rpcQueues.delete(callId);
    },
  );
  return run;
}

// ---------------------------------------------------------------------------
// Context builders
// ---------------------------------------------------------------------------

// Exported so the SSR runtime (ssr-runtime.ts) can build a page-facing
// `serverData` read handle that reuses this module's `send` + `pendingRpcs`
// + reader loop. The render call_id ("r_<n>") correlates DB replies back
// through the shared pendingRpcs map.
export function buildDbReader(callId: string, ssrRead = false): DbReader {
  return {
    ...buildReaderOps(callId, false, ssrRead),
    unsafe: buildReaderOps(callId, true, ssrRead),
  };
}

/**
 * Query-function caller for SSR `serverData.fn(name, args)`. Sends the same
 * `run_fn` frame `ctx.runQuery` uses, on the render's call_id — the host's
 * render loop executes the query with the PAGE's auth context (anonymous on
 * public pages) and rejects anything that isn't a query. Concurrent calls
 * queue on the one call_id, as ctx.runQuery does inside a function.
 */
/** The most bytes one request body to a service instance may hold. */
const SERVICE_BODY_MAX_BYTES = 16 * 1024 * 1024;
/** Statuses whose response has no body. `new Response` refuses a body for them. */
const NULL_BODY_STATUS = new Set([101, 204, 205, 304]);

function serviceError(code: string, message: string): Error {
  const err = new Error(message);
  (err as { code?: string }).code = code;
  return err;
}

/**
 * One request to an instance. The host makes the HTTP call and adds the
 * instance's token, so the token is never in this process. The promise
 * resolves when the response head arrives; the body streams after it.
 */
async function serviceFetch(
  callId: string,
  name: string,
  key: string,
  path: string,
  init: ServiceFetchInit = {},
): Promise<Response> {
  if (typeof path !== "string" || !path.startsWith("/")) {
    throw serviceError("INVALID_ARGS", 'fetch: the path must start with "/"');
  }
  const method = (init.method ?? "GET").toUpperCase();
  // A Request serializes every body type fetch accepts and sets the
  // content type that goes with it (a form's boundary, for one).
  const hasBody = init.body !== undefined && init.body !== null;
  if (hasBody && (method === "GET" || method === "HEAD")) {
    throw serviceError("INVALID_ARGS", `fetch: a ${method} request cannot have a body`);
  }
  const shaped = new Request("http://service.invalid/", {
    method,
    headers: init.headers,
    body: hasBody ? init.body : undefined,
  });
  const body = hasBody ? new Uint8Array(await shaped.arrayBuffer()) : null;
  if (body && body.byteLength > SERVICE_BODY_MAX_BYTES) {
    throw serviceError(
      "SERVICE_BODY_TOO_LARGE",
      `fetch: the request body is ${body.byteLength} bytes; the most is ${SERVICE_BODY_MAX_BYTES}`,
    );
  }
  const headers: [string, string][] = [];
  shaped.headers.forEach((value, headerName) => headers.push([headerName, value]));

  // Cancelling the response body, or the caller's signal, stops the host's
  // request.
  const abort = new AbortController();
  const outer = init.signal;
  if (outer?.aborted) abort.abort(outer.reason);
  else outer?.addEventListener("abort", () => abort.abort(outer.reason), { once: true });

  return new Promise<Response>((resolve, reject) => {
    let controller!: ReadableStreamDefaultController<Uint8Array>;
    let head = false;
    let ended = false;
    const stream = new ReadableStream<Uint8Array>({
      start(c) {
        controller = c;
      },
      cancel(reason) {
        ended = true;
        abort.abort(reason);
      },
    });
    rpcStreaming(
      callId,
      {
        type: "services_op",
        request: {
          op: "fetch",
          name,
          key,
          method,
          path,
          headers,
          ...(body ? { body: Buffer.from(body).toString("base64") } : {}),
        },
      },
      (raw) => {
        const event = raw as { kind?: string; status?: number; headers?: [string, string][]; data?: string };
        if (event.kind === "head" && !head) {
          head = true;
          const status = event.status ?? 502;
          resolve(
            new Response(NULL_BODY_STATUS.has(status) ? null : stream, {
              status,
              headers: event.headers ?? [],
            }),
          );
        } else if (event.kind === "chunk" && head && !ended && event.data) {
          controller.enqueue(new Uint8Array(Buffer.from(event.data, "base64")));
        }
      },
      abort.signal,
      "services",
    ).then(
      () => {
        if (!head) {
          reject(serviceError("SERVICE_REQUEST_FAILED", "the host sent no response"));
        } else if (!ended) {
          ended = true;
          controller.close();
        }
      },
      (err) => {
        if (!head) {
          reject(err);
        } else if (!ended) {
          ended = true;
          controller.error(err);
        }
      },
    );
  });
}

/** `ctx.services` — the machines of a service declared with `per`. */
function buildServices(callId: string): Services {
  const op = (request: Record<string, unknown>) =>
    // Streaming, so the host's heartbeat while a machine is made keeps the
    // call alive past the plain RPC timeout.
    rpcStreaming(callId, { type: "services_op", request }, () => {}, undefined, "services");
  return {
    async instance(name, key) {
      await op({ op: "instance", name, key });
      return {
        name,
        key,
        fetch: (path, init) => serviceFetch(callId, name, key, path, init),
        async store(path, opts) {
          if (typeof path !== "string" || !path.startsWith("/")) {
            throw serviceError("INVALID_ARGS", 'store: the path must start with "/"');
          }
          return (await op({
            op: "store",
            name,
            key,
            method: "GET",
            path,
            file_name: opts.name,
            content_type: opts.contentType ?? null,
            public: opts.public ?? false,
          })) as StoredFile;
        },
      };
    },
    async destroy(name, key) {
      const res = (await op({ op: "destroy", name, key })) as { destroyed?: boolean };
      return res?.destroyed === true;
    },
  };
}

/** `ctx.shards` — shard tickets, signed host-side. */
function buildShards(callId: string): Shards {
  return {
    async ticket(shardId, opts) {
      return rpc(callId, {
        type: "sign_shard_ticket",
        shard: shardId,
        subscriber_id: opts?.subscriberId,
        claims: opts?.claims ?? {},
        ttl_secs: opts?.ttlSecs,
      }) as Promise<string>;
    },
    async create(kind, shardId, params, opts) {
      return rpc(callId, {
        type: "shard_op",
        op: "create",
        kind,
        id: shardId,
        params: params ?? {},
        ...(opts?.machine ? { machine: opts.machine } : {}),
      }) as Promise<ShardInfo>;
    },
    async stop(shardId) {
      return rpc(callId, { type: "shard_op", op: "stop", id: shardId }) as Promise<boolean>;
    },
    async get(shardId) {
      return rpc(callId, { type: "shard_op", op: "get", id: shardId }) as Promise<ShardInfo | null>;
    },
    async list() {
      return rpc(callId, { type: "shard_op", op: "list" }) as Promise<ShardInfo[]>;
    },
    async publish(to, topic, data) {
      await rpc(callId, {
        type: "shard_op",
        op: "publish",
        to,
        topic,
        params: data ?? null,
      });
    },
    async send(shardId, input) {
      await rpc(callId, {
        type: "shard_op",
        op: "send",
        id: shardId,
        params: input ?? null,
      });
    },
    async transfer(from, subscriberId, to, opts) {
      return rpc(callId, {
        type: "shard_op",
        op: "transfer",
        id: from,
        subscriber: subscriberId,
        to,
        claims: opts?.claims ?? null,
      }) as Promise<ShardTransfer>;
    },
  };
}

/**
 * One `files_op`. Each op has its own `op_id`, which the host echoes: a
 * reply that arrives after the op timed out cannot settle a later op of
 * the same call.
 */
function filesOp(callId: string, msg: Record<string, unknown>): Promise<unknown> {
  return rpcDb(callId, { type: "files_op", ...msg });
}

/** `ctx.files` — signed download URLs, minted host-side, and what the host knows of a file. */
export function buildFiles(callId: string): Files {
  return {
    async signedUrl(fileId, opts) {
      return rpc(callId, {
        type: "sign_file_url",
        file_id: fileId,
        ttl_secs: fileUrlTtl("ctx.files.signedUrl", opts?.ttlSecs, SIGNED_URL_MAX_TTL_SECS),
      }) as Promise<string>;
    },
    async info(fileId) {
      return filesOp(callId, { op: "info", file_id: fileId }) as Promise<FileInfo | null>;
    },
  };
}

/** `ctx.files` in an action: {@link buildFiles} plus store, read and delete. */
export function buildActionFiles(callId: string): ActionFiles {
  return {
    ...buildFiles(callId),
    async store(data, opts) {
      const size =
        typeof data === "string" ? new TextEncoder().encode(data).byteLength : data.byteLength;
      // Refused here, before encoding: a larger message would exceed the
      // runner's frame limit and never reach the host's check.
      if (size > FILES_STORE_MAX_BYTES) {
        const err = new Error(
          `ctx.files.store accepts at most ${FILES_STORE_MAX_BYTES} bytes (got ${size})`,
        );
        (err as { code?: string }).code = "FILE_TOO_LARGE";
        throw err;
      }
      return filesOp(callId, {
        op: "store",
        name: opts.name,
        content_type: opts.contentType ?? null,
        public: opts.public ?? false,
        data_base64: toBase64(data),
      }) as Promise<StoredFile>;
    },
    async storeFromUrl(url, opts) {
      return filesOp(callId, {
        op: "store_from_url",
        url,
        name: opts.name,
        content_type: opts.contentType ?? null,
        public: opts.public ?? false,
      }) as Promise<StoredFile>;
    },
    async externalUrl(fileId, opts) {
      const out = (await filesOp(callId, {
        op: "external_url",
        file_id: fileId,
        ttl_secs:
          fileUrlTtl("ctx.files.externalUrl", opts?.ttlSecs, EXTERNAL_URL_MAX_TTL_SECS) ?? null,
      })) as { url: string };
      return out.url;
    },
    async delete(fileId) {
      return filesOp(callId, {
        op: "delete",
        file_id: fileId,
      }) as Promise<{ deleted: boolean }>;
    },
    async read(fileId) {
      const out = (await filesOp(callId, { op: "read", file_id: fileId })) as {
        id: string;
        contentType: string | null;
        size: number;
        data_base64: string;
      };
      return { id: out.id, contentType: out.contentType ?? null, size: out.size, data: fromBase64(out.data_base64) };
    },
  };
}

/** Largest `ctx.files.store` payload. Mirrors the host's
 *  FILES_STORE_MAX_BYTES; `PYLON_MAX_UPLOAD_BYTES` can lower the host's. */
const FILES_STORE_MAX_BYTES = 25 * 1024 * 1024;

/** `ctx.crdt` — see {@link Crdt}. */
function buildCrdt(callId: string): Crdt {
  const ops = (unsafeOp: boolean): Omit<Crdt, "unsafe"> => {
    const call = (entity: string, id: string, op: Record<string, unknown>) =>
      rpcDb(callId, { type: "crdt_op", entity, id, unsafe_op: unsafeOp, ...op }) as Promise<
        Record<string, string> | null
      >;
    return {
      async snapshot(entity, id) {
        const res = await call(entity, id, { op: "snapshot" });
        return res ? fromBase64(res.snapshot) : null;
      },
      async since(entity, id, version) {
        const res = await call(entity, id, { op: "since", version_base64: toBase64(version) });
        return res ? fromBase64(res.update) : null;
      },
      async apply(entity, id, update) {
        await call(entity, id, { op: "apply", update_base64: toBase64(update) });
      },
    };
  };
  return { ...ops(false), unsafe: ops(true) };
}

/** Bytes of a base64 string. */
function fromBase64(data: string): Uint8Array {
  const buf = Buffer.from(data, "base64");
  return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
}

/** Base64 of bytes, or of a string's UTF-8 encoding. */
function toBase64(data: Uint8Array | ArrayBuffer | string): string {
  const bytes =
    typeof data === "string"
      ? new TextEncoder().encode(data)
      : data instanceof ArrayBuffer
        ? new Uint8Array(data)
        : data;
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
}

export function buildSsrFnCaller(
  callId: string,
): (name: string, args?: Record<string, unknown>) => Promise<unknown> {
  return (name, args) =>
    rpc(callId, {
      type: "run_fn",
      fn_name: name,
      fn_type: "query",
      args: args ?? {},
    });
}

function buildReaderOps(
  callId: string,
  unsafeOp: boolean,
  // `ssrRead`: true when the reader backs SSR `serverData.*` (results are
  // serialized into the client-visible `__PYLON_DATA__` blob). The Rust side
  // then applies the same per-row policy filter + `server_only`/`passwordHash`
  // projection the entity/sync read API does — UNLESS `unsafe_op` is also set
  // (`serverData.unsafe.*` stays server-trust). Server-function `ctx.db.*`
  // leaves it false and reads raw.
  ssrRead = false,
): Omit<DbReader, "unsafe"> {
  // All DB ops use rpcDb so Promise.all over ctx.db reads can run in
  // parallel without colliding on the outer call_id key.
  //
  // `unsafeOp` flag: when true, the emitted DbOp messages carry
  // `unsafe_op: true` so the Rust side knows to skip the
  // caller-aware policy gate (in Phase 2 — see
  // pylon-functions/protocol.rs). Plain ctx.db.* leaves the flag
  // off (the safe default); ctx.db.unsafe.* sets it.
  return {
    async get(entity, id) {
      return (await rpcDb(callId, {
        type: "db",
        op: "get",
        entity,
        id,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async list(entity) {
      return (await rpcDb(callId, {
        type: "db",
        op: "list",
        entity,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async lookup(entity, field, value) {
      return (await rpcDb(callId, {
        type: "db",
        op: "lookup",
        entity,
        field,
        value,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async query(entity, filter) {
      return (await rpcDb(callId, {
        type: "db",
        op: "query",
        entity,
        data: filter,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async count(entity, filter) {
      const result = (await rpcDb(callId, {
        type: "db",
        op: "count",
        entity,
        data: filter ?? {},
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as { count: number };
      return result.count;
    },
    async queryGraph(query) {
      return (await rpcDb(callId, {
        type: "db",
        op: "query_graph",
        entity: "",
        data: query,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async paginate(entity, opts) {
      // Clamp on the client side too so a caller never wastes a round trip
      // with out-of-range values. The Rust side re-clamps.
      const numItems = Math.max(1, Math.min(1000, opts.numItems | 0));
      return (await rpcDb(callId, {
        type: "db",
        op: "paginate",
        entity,
        after: opts.cursor ?? undefined,
        limit: numItems,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async search(entity, query) {
      return (await rpcDb(callId, {
        type: "db",
        op: "search",
        entity,
        data: query,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
    async vectorSearch(entity, query) {
      return (await rpcDb(callId, {
        type: "db",
        op: "vector_search",
        entity,
        data: query,
        unsafe_op: unsafeOp,
        ssr_read: ssrRead,
      })) as any;
    },
  };
}

export function buildDbWriter(callId: string): DbWriter {
  // Top-level `ctx.db` is the safe path. `ctx.db.unsafe` is the
  // escape hatch — same surface, every emitted op carries
  // `unsafe_op: true` so the future caller-aware policy gate
  // (PYLON_STRICT_FN_POLICIES) skips enforcement. Use sparingly,
  // with a justifying comment, ideally in code that runs only
  // from server-internal callers (webhooks, cron sweeps, admin
  // tools).
  //
  // The unsafe surface carries no `.unsafe` of its own — chaining
  // is a compile error AND a self-reference would loop on JSON
  // serialization.
  return { ...buildWriterOps(callId, false), unsafe: buildWriterOps(callId, true) };
}

function buildWriterOps(callId: string, unsafeOp: boolean): Omit<DbWriter, "unsafe"> {
  return {
    ...buildReaderOps(callId, unsafeOp),
    async insert(entity, data) {
      const r = (await rpcDb(callId, {
        type: "db",
        op: "insert",
        entity,
        data,
        unsafe_op: unsafeOp,
      })) as { id: string };
      return r.id;
    },
    async update(entity, id, data) {
      const r = (await rpcDb(callId, {
        type: "db",
        op: "update",
        entity,
        id,
        data,
        unsafe_op: unsafeOp,
      })) as { updated: boolean };
      return r.updated;
    },
    async insertMany(entity, rows) {
      if (rows.length === 0) return [];
      const r = (await rpcDb(callId, {
        type: "db",
        op: "insert_many",
        entity,
        data: rows,
        unsafe_op: unsafeOp,
      })) as { ids: string[] };
      return r.ids;
    },
    async updateMany(entity, rows) {
      if (rows.length === 0) return [];
      const r = (await rpcDb(callId, {
        type: "db",
        op: "update_many",
        entity,
        data: rows,
        unsafe_op: unsafeOp,
      })) as { updated: boolean[] };
      return r.updated;
    },
    async delete(entity, id) {
      const r = (await rpcDb(callId, {
        type: "db",
        op: "delete",
        entity,
        id,
        unsafe_op: unsafeOp,
      })) as { deleted: boolean };
      return r.deleted;
    },
    async link(entity, id, relation, targetId) {
      const r = (await rpcDb(callId, {
        type: "db",
        op: "link",
        entity,
        id,
        relation,
        target_id: targetId,
        unsafe_op: unsafeOp,
      })) as { linked: boolean };
      return r.linked;
    },
    async unlink(entity, id, relation) {
      const r = (await rpcDb(callId, {
        type: "db",
        op: "unlink",
        entity,
        id,
        relation,
        unsafe_op: unsafeOp,
      })) as { unlinked: boolean };
      return r.unlinked;
    },
    async advisoryLock(key) {
      // The lock key rides on `entity` to avoid carving a new field
      // for a single op. The Rust dispatcher matches on `op:
      // "advisory_lock"` and treats `entity` as the key string.
      await rpcDb(callId, {
        type: "db",
        op: "advisory_lock",
        entity: key,
        unsafe_op: unsafeOp,
      });
    },
  };
}

function buildStream(callId: string, streamId?: string): Stream {
  return {
    // Host-assigned resumable-stream id (SSE fn path only). Persist it
    // to let other devices attach via GET /api/fn-streams/<id>.
    id: streamId,
    write(data: string) {
      // Stream messages are fire-and-forget; they don't get a `result` reply.
      send({ type: "stream", call_id: callId, data });
    },
    writeEvent(event: string, data: string) {
      send({ type: "stream", call_id: callId, data, event });
    },
  };
}

function buildScheduler(callId: string): Scheduler {
  return {
    async runAfter(delayMs, fnName, args) {
      const r = (await rpc(callId, {
        type: "schedule",
        fn_name: fnName,
        args,
        delay_ms: delayMs,
      })) as { id?: string };
      return r.id || "";
    },
    async runAt(timestamp, fnName, args) {
      const r = (await rpc(callId, {
        type: "schedule",
        fn_name: fnName,
        args,
        run_at: timestamp,
      })) as { id?: string };
      return r.id || "";
    },
    async cancel(scheduleId) {
      return (await rpc(callId, {
        type: "cancel_schedule",
        schedule_id: scheduleId,
      })) as { cancelled: boolean };
    },
  };
}

/**
 * Build the email sender that round-trips through the host runtime.
 *
 * Each `send` emits a `send_email` protocol message; the runtime
 * forwards to whatever transport PYLON_EMAIL_PROVIDER points at and
 * replies success or error. Errors arrive as thrown exceptions on
 * the action's await, just like every other RPC. No silent failures.
 */
// Mirrors the Rust-side guard in the send_email dispatch arm: attachments
// ride one NDJSON line, so an oversized payload is an unbounded allocation
// on both sides of the pipe. Reject before any framing happens.
const EMAIL_MAX_ATTACHMENT_B64_BYTES = 15 * 1024 * 1024;
const EMAIL_MAX_ATTACHMENTS = 20;

function buildEmail(callId: string): EmailSender {
  async function send(
    toOrOptions: string | EmailOptions,
    subject?: string,
    body?: string,
  ): Promise<void> {
    // Options form: first argument is the message object.
    if (typeof toOrOptions === "object" && toOrOptions !== null) {
      const opts = toOrOptions;
      const attachments = opts.attachments ?? [];
      if (attachments.length > EMAIL_MAX_ATTACHMENTS) {
        throw new Error(
          `ctx.email.send: ${attachments.length} attachments exceeds the limit of ${EMAIL_MAX_ATTACHMENTS} per email`,
        );
      }
      const b64Total = attachments.reduce(
        (n: number, a: EmailAttachment) => n + a.content.length,
        0,
      );
      if (b64Total > EMAIL_MAX_ATTACHMENT_B64_BYTES) {
        throw new Error(
          `ctx.email.send: attachments total ${b64Total} base64 bytes, exceeding the ${EMAIL_MAX_ATTACHMENT_B64_BYTES}-byte limit (≈11MB of raw file data)`,
        );
      }
      await rpc(callId, {
        type: "send_email",
        to: opts.to,
        subject: opts.subject,
        body: opts.text,
        html: opts.html,
        // Wire fields are snake_case; contentType is the TS-facing name.
        attachments: attachments.map((a: EmailAttachment) => ({
          filename: a.filename,
          content_type: a.contentType,
          content: a.content,
        })),
      });
      return;
    }
    // Positional form: send(to, subject, body).
    await rpc(callId, {
      type: "send_email",
      to: toOrOptions,
      subject,
      body,
    });
  }
  return { send } as EmailSender;
}

/**
 * Build the LLM client that round-trips through the host runtime.
 *
 * Each call emits an `llm_complete` protocol message; the runtime
 * forwards to the configured provider (PYLON_LLM_PROVIDER) and replies
 * with the parsed response. The host enforces model-allowlist gating
 * for non-admin callers — that's why the API key never leaves the
 * server process.
 *
 * Errors carry an `err.code` so handlers can branch on `LLM_NOT_CONFIGURED`
 * vs `PROVIDER_HTTP_429` vs `MODEL_NOT_ALLOWED` without parsing message
 * strings.
 */
export function buildLlm(callId: string): Llm {
  return {
    async complete(request: LlmCompleteRequest): Promise<LlmCompleteResponse> {
      return (await rpc(callId, {
        type: "llm_complete",
        request,
      })) as LlmCompleteResponse;
    },

    async stream(
      request: LlmCompleteRequest,
      onEvent: (event: LlmStreamEvent) => void,
      options?: { signal?: AbortSignal },
    ): Promise<LlmCompleteResponse> {
      return (await rpcStreaming(
        callId,
        { type: "llm_stream", request },
        (event) => onEvent(event as LlmStreamEvent),
        options?.signal,
      )) as LlmCompleteResponse;
    },

    async embed(
      input: string[],
      opts?: { model?: string },
    ): Promise<number[][]> {
      // op_id-keyed rpc so concurrent embeds in one handler demux.
      const resp = (await rpcDb(callId, {
        type: "llm_embed",
        request: { input, model: opts?.model },
      })) as { embeddings: number[][] };
      return resp.embeddings;
    },
  };
}

/**
 * Build the room broadcaster. One `room_broadcast` message per call;
 * the host fans the event out through the same RoomManager the
 * `/api/rooms/*` routes use, so a server push and a member push land
 * on subscribers identically.
 */
export function buildRooms(callId: string): Rooms {
  return {
    async broadcast(room: string, topic: string, data?: unknown) {
      return (await rpcDb(callId, {
        type: "room_broadcast",
        room,
        topic,
        data: data ?? {},
      })) as { delivered: boolean };
    },
  };
}

/**
 * Build `ctx.workflows` — start a durable workflow or deliver an event
 * to a waiting one, from mutation/action code. Round-trips a
 * `workflow_op` frame to the host's WorkflowEngine; the engine's driver
 * takes it from there, so `start` returns the instance id immediately.
 * Uses the queued call_id-keyed `rpc` (the reply carries no op_id).
 */
/** Build `ctx.audit` — round-trips `audit_op` frames to the host. */
export function buildAudit(callId: string): Audit {
  return {
    async log(event) {
      return (await rpc(callId, {
        type: "audit_op",
        op: "log",
        action: event.action,
        entity: event.entity ?? null,
        entity_id: event.entityId ?? null,
        subject: event.subject ?? null,
        meta: event.meta ?? null,
      })) as { id: string };
    },
    async list(filter) {
      return (await rpc(callId, {
        type: "audit_op",
        op: "list",
        action: filter?.action ?? null,
        entity: filter?.entity ?? null,
        entity_id: filter?.entityId ?? null,
        actor: filter?.actor ?? null,
        tenant: filter?.tenant ?? null,
        before: filter?.before ?? null,
        before_id: filter?.beforeId ?? null,
        limit: filter?.limit ?? null,
      })) as AuditEntry[];
    },
  };
}

/** Build `ctx.apiKeys` — round-trips `api_key_op` frames to the host. */
export function buildApiKeys(callId: string): ApiKeys {
  return {
    async create(options) {
      // A value Rust cannot read as u64 would be dropped by the host and
      // leave the call waiting; NaN would turn into "never expires".
      const exp = options.expiresAt;
      if (exp !== undefined && !(Number.isSafeInteger(exp) && exp >= 0)) {
        const err = new Error("ctx.apiKeys.create expiresAt must be a whole number of unix seconds, 0 or more");
        (err as { code?: string }).code = "INVALID_ARGS";
        throw err;
      }
      return (await rpc(callId, {
        type: "api_key_op",
        op: "create",
        user_id: options.userId,
        name: options.name ?? null,
        expires_at: options.expiresAt ?? null,
      })) as { key: string; id: string; prefix: string; expiresAt: number | null };
    },
    async revoke(options) {
      return (await rpc(callId, {
        type: "api_key_op",
        op: "revoke",
        user_id: options.userId,
        key_id: options.keyId,
      })) as { revoked: boolean };
    },
  };
}

export function buildWorkflows(callId: string): Workflows {
  return {
    async start(name: string, input?: unknown, opts?: { key?: string }) {
      return (await rpc(callId, {
        type: "workflow_op",
        op: "start",
        name,
        input: input ?? null,
        key: opts?.key ?? null,
      })) as { id: string; created: boolean };
    },
    async sendEvent(workflowId: string, event: string, data?: unknown) {
      return (await rpc(callId, {
        type: "workflow_op",
        op: "send_event",
        workflow_id: workflowId,
        event,
        data: data ?? null,
      })) as { delivered: boolean; buffered: boolean };
    },
    async cancel(workflowId: string, opts?: { reason?: string }) {
      return (await rpc(callId, {
        type: "workflow_op",
        op: "cancel",
        workflow_id: workflowId,
        reason: opts?.reason ?? null,
      })) as { cancelled: boolean };
    },
    async get(workflowId: string) {
      return (await rpc(callId, {
        type: "workflow_op",
        op: "get",
        workflow_id: workflowId,
      })) as WorkflowRunSummary | null;
    },
    async list(filter) {
      return (await rpc(callId, {
        type: "workflow_op",
        op: "list",
        name: filter?.name ?? null,
        key: filter?.key ?? null,
        status: filter?.status ?? null,
        limit: filter?.limit ?? null,
      })) as WorkflowRunSummary[];
    },
  };
}

/**
 * Build the connection registry that round-trips through the host.
 * Each method emits a `{type:"connection", op:"..."}` message;
 * the host's ConnectionManager runs the actual OAuth flow + DB
 * read/write and returns the typed reply.
 */
function buildConnections(callId: string): Connections {
  return {
    async authorizeUrl(name, opts) {
      const data = (await rpc(callId, {
        type: "connection",
        op: "authorize_url",
        payload: {
          name,
          post_redirect: opts?.postRedirect,
        },
      })) as { url: string };
      return data;
    },
    async get(name) {
      const data = (await rpc(callId, {
        type: "connection",
        op: "get",
        payload: { name },
      })) as {
        access_token: string;
        scope: string | null;
        expires_at: number | null;
        account_id: string | null;
        metadata: Record<string, unknown> | null;
        credentials: Record<string, string> | null;
      };
      return {
        accessToken: data.access_token,
        scope: data.scope,
        expiresAt: data.expires_at,
        accountId: data.account_id ?? null,
        metadata: data.metadata ?? null,
        credentials: data.credentials ?? null,
      };
    },
    async list() {
      const data = (await rpc(callId, {
        type: "connection",
        op: "list",
        payload: {},
      })) as {
        connections: Array<{
          name: string;
          provider: string;
          owner: "user" | "app";
          kind: "oauth" | "api_key";
          connected: boolean;
          account_id: string | null;
          scope: string | null;
          expires_at: number | null;
          updated_at: number | null;
        }>;
      };
      // Linked connections only, as before app connections existed.
      return {
        connections: data.connections
          .filter((c) => c.connected)
          .map((c) => ({
            name: c.name,
            provider: c.provider,
            owner: c.owner,
            kind: c.kind,
            accountId: c.account_id,
            scope: c.scope,
            expiresAt: c.expires_at,
            updatedAt: c.updated_at ?? 0,
          })),
      };
    },
    async setCredentials(name, credentials) {
      const data = (await rpc(callId, {
        type: "connection",
        op: "set_credentials",
        payload: { name, credentials },
      })) as { connected: boolean; account_id: string | null };
      return { connected: data.connected, accountId: data.account_id ?? null };
    },
    async disconnect(name) {
      return (await rpc(callId, {
        type: "connection",
        op: "disconnect",
        payload: { name },
      })) as { disconnected: boolean };
    },
  };
}

/**
 * `ctx.domains` — platform (tenant) custom domains. Pure TS: proxies to the
 * Pylon Cloud control plane over HTTP, authed by the machine's own
 * `PYLON_DOMAINS_TOKEN` (a plain env var stamped at deploy — not a shared
 * credential, so no Rust-side transport hook like ctx.email needs). Fails LOUD
 * with `DOMAINS_NOT_CONFIGURED` when the cloud env is absent (self-host), rather
 * than silently no-opping — a call that looks like it attached a domain but
 * didn't would be a worse footgun.
 */
function buildDomains(): Domains {
  const cloudUrl = (process.env.PYLON_CLOUD_URL || "").replace(/\/+$/, "");
  const token = process.env.PYLON_DOMAINS_TOKEN || "";

  async function call<T>(
    endpoint: string,
    body: Record<string, unknown>,
  ): Promise<T> {
    if (!cloudUrl || !token) {
      const e = new Error(
        "custom domains require Pylon Cloud (PYLON_CLOUD_URL / PYLON_DOMAINS_TOKEN are not set on this machine)",
      );
      (e as any).code = "DOMAINS_NOT_CONFIGURED";
      throw e;
    }
    const res = await fetch(`${cloudUrl}/api/fn/${endpoint}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify(body),
    });
    const text = await res.text();
    let json: any = {};
    try {
      json = text ? JSON.parse(text) : {};
    } catch {
      json = {};
    }
    // /api/fn returns the handler's raw value on 200, or
    // {error:{code,message}} on failure (crates/router json_error).
    if (!res.ok || json?.error) {
      const err = new Error(
        json?.error?.message || `platform-domains ${endpoint} failed (${res.status})`,
      );
      (err as any).code = json?.error?.code || "DOMAINS_REQUEST_FAILED";
      throw err;
    }
    return json as T;
  }

  return {
    add: (hostname: string) =>
      call<TenantDomainResult>("provisionTenantDomain", { hostname }),
    status: (hostname: string) =>
      call<TenantDomainResult>("getTenantDomainStatus", { hostname }),
    remove: (hostname: string) =>
      call<{ hostname: string; removed: boolean }>("removeTenantDomain", {
        hostname,
      }),
    list: () => call<{ hosts: string[] }>("listProjectTrustedHosts", {}),
    search: (query: string, opts?: { suggest?: boolean; tldFilter?: string[] }) =>
      call<{ results: DomainAvailability[] }>("searchAvailableDomains", {
        query,
        ...(opts ?? {}),
      }),
    register: (domainName: string, opts?: RegisterDomainOptions) =>
      call<RegisteredDomainResult>("registerCustomerDomain", {
        domainName,
        ...(opts ?? {}),
      }),
  };
}

function buildActionCtx(
  callId: string,
  auth: AuthInfo,
  stream: Stream,
  scheduler: Scheduler,
  email: EmailSender,
  llm: Llm,
  rooms: Rooms,
  connections: Connections,
  request?: unknown
): ActionCtx {
  // The host sends `request` as snake_case JSON (`raw_body`); normalize it
  // to the camelCase shape documented in ActionCtx so action authors don't
  // have to care about the transport. Absent when invoked programmatically.
  let normalizedRequest: ActionCtx["request"];
  if (request && typeof request === "object") {
    const r = request as Record<string, unknown>;
    normalizedRequest = {
      method: String(r.method ?? ""),
      path: String(r.path ?? ""),
      url: String(r.url ?? ""),
      headers: (r.headers as Record<string, string>) ?? {},
      rawBody: String(r.raw_body ?? r.rawBody ?? ""),
      clientIp:
        typeof (r.client_ip ?? r.clientIp) === "string"
          ? String(r.client_ip ?? r.clientIp)
          : null,
    };
  }
  return {
    auth,
    stream,
    scheduler,
    email,
    llm,
    rooms,
    connections,
    workflows: buildWorkflows(callId),
    audit: buildAudit(callId),
    apiKeys: buildApiKeys(callId),
    agents: {
      async run(name, options) {
        if (!options || typeof options.as?.userId !== "string") {
          const err = new Error(
            "ctx.agents.run needs as.userId: the user the run belongs to",
          );
          (err as { code?: string }).code = "INVALID_ARGS";
          throw err;
        }
        const context = options.context;
        if (
          context !== undefined &&
          context !== null &&
          (typeof context !== "object" || Array.isArray(context))
        ) {
          const err = new Error("ctx.agents.run: context must be a plain object");
          (err as { code?: string }).code = "INVALID_ARGS";
          throw err;
        }
        const args: Record<string, unknown> = { input: options.input };
        if (options.runId !== undefined) args.runId = options.runId;
        if (options.title !== undefined) args.title = options.title;
        return rpc(callId, {
          type: "run_agent",
          agent: name,
          args,
          user_id: options.as.userId,
          admin: options.as.admin === true,
          context: options.context ?? null,
        }) as Promise<any>;
      },
    },
    domains: buildDomains(),
    env: process.env as Record<string, string>,
    async runQuery(fnName, args) {
      return rpc(callId, {
        type: "run_fn",
        fn_name: fnName,
        fn_type: "query",
        args,
      }) as Promise<any>;
    },
    async runMutation(fnName, args) {
      return rpc(callId, {
        type: "run_fn",
        fn_name: fnName,
        fn_type: "mutation",
        args,
      }) as Promise<any>;
    },
    error(code, message) {
      const err = new Error(message);
      (err as any).code = code;
      return err;
    },
    files: buildActionFiles(callId),
    crdt: buildCrdt(callId),
    shards: buildShards(callId),
    services: buildServices(callId),
    // Actions have no ctx.db; read membership via the built-in internal query.
    requireMember: makeRequireMember(auth.userId, (entity, filter) =>
      rpc(callId, {
        type: "run_fn",
        fn_name: "__pylonMemberLookup",
        fn_type: "query",
        args: { entity, filter },
      }) as Promise<any[]>,
    ),
    request: normalizedRequest,
    response,
  };
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

const registry = new Map<string, FnDefinition>();

// Built-in internal query backing `ctx.requireMember` on ACTION ctx — actions
// have no `ctx.db`, so they read membership via `runQuery` to this. Registered
// before app fns load (so the host sees it in the registration list and an
// action's runQuery dispatches back here); app fns load by filename basename so
// they can't collide with this reserved name. The read is policy-gated like any
// ctx.db read, which is fine: a member can always read their own membership row.
registry.set("__pylonMemberLookup", {
  type: "query",
  internal: true,
  handler: async (ctx: any, args: any) =>
    ctx.db.query(args.entity, { ...(args.filter ?? {}), $limit: 1 }),
} as FnDefinition);

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

/** Why a `ctx.agents.run` target may not run, or null when it may. */
function agentInvocationRefusal(
  def: FnDefinition,
  rawAuth: AuthInfo,
): { code: string; message: string } | null {
  if (!isAgentDefinition(def)) {
    return {
      code: "AGENT_NOT_FOUND",
      message: "ctx.agents.run can only run a function defined with agent()",
    };
  }
  const auth = normalizeAuthClaims(rawAuth as unknown as Record<string, unknown>);
  const mode = (def as { auth?: string }).auth ?? "user";
  if (mode === "admin" && !auth.isAdmin) {
    return {
      code: "FORBIDDEN",
      message:
        "this agent is declared auth: \"admin\"; pass as: { userId, admin: true } from an admin caller",
    };
  }
  if ((mode === "user" || mode === "admin") && !auth.userId) {
    return { code: "UNAUTHENTICATED", message: "the agent needs a user" };
  }
  return null;
}

const reportedArgs = new Set<string>();

/** Log each undeclared argument once per function, for the developer. */
function reportUndeclaredArgs(fnName: string, fields: string[]): void {
  for (const field of fields.slice(0, 20)) {
    // Array positions and caller-chosen names must not grow the set.
    const key = `${fnName}: ${field.replace(/\[\d+\]/g, "[]").slice(0, 100)}`;
    if (reportedArgs.has(key) || reportedArgs.size >= 500) continue;
    reportedArgs.add(key);
    console.warn(
      `[functions] ${key} is not in the function's args, so the handler does not get it. ` +
        "Add it to args to use it.",
    );
  }
}

async function handleCall(msg: CallMessage): Promise<void> {
  const limit = rpcTimeoutForFunction(registry.get(msg.fn_name)?.timeout);
  if (limit !== RPC_TIMEOUT_MS) callRpcTimeouts.set(msg.call_id, limit);
  try {
    await runCall(msg);
  } finally {
    callRpcTimeouts.delete(msg.call_id);
  }
}

async function runCall(msg: CallMessage): Promise<void> {
  const def = registry.get(msg.fn_name);

  if (!def) {
    send({
      type: "error",
      call_id: msg.call_id,
      code: "FN_NOT_FOUND",
      message: `Function "${msg.fn_name}" not registered`,
    });
    return;
  }

  // Enforce that the caller's declared fn_type matches what's registered.
  // Without this, a buggy or malicious peer could label a mutation call as
  // a query and break host-side assumptions about side effects / auth.
  // Accept msg.fn_type undefined for backwards compatibility — the host
  // always sends it in current versions.
  if (msg.fn_type && msg.fn_type !== def.type) {
    send({
      type: "error",
      call_id: msg.call_id,
      code: "FN_TYPE_MISMATCH",
      message: `Function "${msg.fn_name}" is registered as ${def.type}, not ${msg.fn_type}`,
    });
    return;
  }

  // `ctx.agents.run`: the host checked who may start this and as whom.
  // What is left is the target: it must be an agent, and the identity
  // must satisfy the agent's own auth mode, exactly as an HTTP call to
  // it would have to.
  if (msg.agent) {
    const refusal = agentInvocationRefusal(def, msg.auth);
    if (refusal) {
      send({ type: "error", call_id: msg.call_id, ...refusal });
      return;
    }
  }

  let args = msg.args;
  if (def.args) {
    const checked = validateArgs(msg.args, def.args);
    if (!checked.valid) {
      send({
        type: "error",
        call_id: msg.call_id,
        code: "INVALID_ARGS",
        message: checked.errors.join("; "),
      });
      return;
    }
    args = checked.args;
    // The host passes the body of a webhook as `rawBody`, declared or not.
    const { rawBody } = msg.args as { rawBody?: unknown };
    if ((msg as { request?: unknown }).request && typeof rawBody === "string") {
      args.rawBody = rawBody;
    }
    reportUndeclaredArgs(msg.fn_name, checked.undeclared.filter((f) => f !== "rawBody"));
  }

  // Cooperative cancellation. The host's `cancel` frame aborts this
  // controller; ctx.signal lets a handler thread it into fetch / SDK
  // calls so a cancelled call stops burning tokens, not just replies.
  const abort = new AbortController();
  callAborts.set(msg.call_id, abort);

  const stream = buildStream(
    msg.call_id,
    (msg as { stream_id?: string }).stream_id,
  );
  const scheduler = buildScheduler(msg.call_id);
  const email = buildEmail(msg.call_id);
  const llm = buildLlm(msg.call_id);
  const rooms = buildRooms(msg.call_id);
  const connections = buildConnections(msg.call_id);

  // Normalize the Rust-side auth envelope (snake_case) to the camelCase
  // shape that AuthInfo documents. Handlers read `ctx.auth.userId`; the
  // wire uses `user_id`. Without this adapter every handler's
  // `if (!ctx.auth.userId)` check fires and authenticated calls come
  // back as UNAUTHENTICATED. Accept both shapes so old TS runtimes that
  // already got camelCase don't regress.
  const rawAuth = msg.auth as unknown as Record<string, unknown>;
  const auth: AuthInfo = {
    ...normalizeAuthClaims(rawAuth),
    // `elevate` round-trips through the host runtime which mutates
    // the per-call caller_is_admin flag — that's what subsequent
    // scheduler.runAfter() reads. We also mutate the local
    // `auth.isAdmin` so handler code that re-checks `ctx.auth.isAdmin`
    // after elevation sees the new value (it would otherwise stay
    // false even though scheduling now works, which is confusing).
    async elevate(options: { admin: boolean; reason: string }) {
      await rpc(msg.call_id, {
        type: "elevate_auth",
        admin: options.admin,
        reason: options.reason,
      });
      if (options.admin) {
        // Mutate in-place. AuthInfo isn't frozen and handlers hold a
        // reference, so the read on the next line of their code
        // reflects the elevated state.
        (auth as { isAdmin: boolean }).isAdmin = true;
      }
    },
    // Both round-trip to the host, which gates them (function type, whose
    // token) and reads the account store or this app's OIDC token store.
    async providerToken(provider: string, opts?: { userId?: string }) {
      return ((await rpc(msg.call_id, {
        type: "auth_op",
        op: "provider_token",
        provider,
        user_id: opts?.userId ?? null,
      })) ?? null) as ProviderToken | null;
    },
    async verifyOidcToken(token: string) {
      return ((await rpc(msg.call_id, {
        type: "auth_op",
        op: "verify_oidc_token",
        token,
      })) ?? null) as VerifiedOidcToken | null;
    },
  };

  // Env is read-only config — safe to expose on every ctx variant. Without
  // this, queries/mutations that need a config flag have to be declared as
  // actions just to reach `process.env`, which is a footgun: the failure
  // mode is `ctx.env.X` throwing "cannot read properties of undefined" at
  // runtime, with no compile-time hint.
  const env = process.env as Record<string, string>;

  let ctx: QueryCtx | MutationCtx | ActionCtx;
  switch (def.type) {
    case "query": {
      // ctx.llm is intentionally absent on queries — reactive
      // re-runs would re-bill the LLM call on every dep change.
      // Move LLM calls into actions / mutations.
      const reader = buildDbReader(msg.call_id);
      ctx = {
        db: reader,
        auth,
        env,
        // No transaction to roll back here — this is purely so a query
        // can fail with a code the caller can branch on.
        error(code, message) {
          const err = new Error(message);
          (err as any).code = code;
          return err;
        },
        requireMember: makeRequireMember(auth.userId, (entity, filter) =>
          reader.query(entity, { ...filter, $limit: 1 }),
        ),
        // Typed as read-only `Files`; `store`/`delete` still exist at runtime
        // so a call from a query or mutation gets the host's
        // FILES_WRITE_NOT_ALLOWED instead of a TypeError.
        files: buildActionFiles(msg.call_id),
        // Not on the query or mutation type; present at runtime so a call
        // gets the host's CRDT_ACTIONS_ONLY instead of a TypeError.
        crdt: buildCrdt(msg.call_id),
        shards: buildShards(msg.call_id),
        // Not on the query or mutation type; present at runtime so a call
        // gets the host's SERVICES_ACTIONS_ONLY instead of a TypeError.
        services: buildServices(msg.call_id),
      };
      break;
    }
    case "mutation": {
      const writer = buildDbWriter(msg.call_id);
      ctx = {
        db: writer,
        auth,
        stream,
        scheduler,
        env,
        llm,
        rooms,
        connections,
        workflows: buildWorkflows(msg.call_id),
        audit: buildAudit(msg.call_id),
        error(code, message) {
          const err = new Error(message);
          (err as any).code = code;
          return err;
        },
        requireMember: makeRequireMember(auth.userId, (entity, filter) =>
          writer.query(entity, { ...filter, $limit: 1 }),
        ),
        // Typed as read-only `Files`; `store`/`delete` still exist at runtime
        // so a call from a query or mutation gets the host's
        // FILES_WRITE_NOT_ALLOWED instead of a TypeError.
        files: buildActionFiles(msg.call_id),
        // Not on the query or mutation type; present at runtime so a call
        // gets the host's CRDT_ACTIONS_ONLY instead of a TypeError.
        crdt: buildCrdt(msg.call_id),
        shards: buildShards(msg.call_id),
        // Not on the query or mutation type; present at runtime so a call
        // gets the host's SERVICES_ACTIONS_ONLY instead of a TypeError.
        services: buildServices(msg.call_id),
      };
      break;
    }
    case "action":
      ctx = buildActionCtx(
        msg.call_id,
        auth,
        stream,
        scheduler,
        email,
        llm,
        rooms,
        connections,
        (msg as unknown as { request?: unknown }).request,
      );
      break;
  }

  // Expose the cancellation signal on every ctx variant. Assigned after
  // the switch so all three ctx shapes get it without threading another
  // parameter through each builder.
  (ctx as { signal?: AbortSignal }).signal = abort.signal;
  if (msg.agent) {
    // Read by the agent loop only. A symbol key, so nothing a client
    // sends (args are plain JSON) can set it.
    (ctx as unknown as Record<symbol, unknown>)[AGENT_INVOCATION] = {
      context: msg.agent.context ?? null,
    };
  }

  try {
    const result = await def.handler(ctx, args);
    if (cancelledCalls.has(msg.call_id)) return;
    // `return ctx.error(...)` instead of `throw ctx.error(...)` is a
    // common slip. An Error has no JSON shape, so a returned one can
    // only mean the handler meant to fail: treat it as thrown so the
    // caller gets the error code, not a 200 with `{}`.
    if (result instanceof Error) throw result;
    send({
      type: "return",
      call_id: msg.call_id,
      value: result ?? null,
      ...(isBuiltResponse(result) ? { raw_response: true } : {}),
    });
  } catch (err: any) {
    // A cancelled call's host stopped listening — its demux route is
    // gone, so any frame we send is dropped unread. Skip the send (and
    // the redaction logging: CALL_CANCELLED is the expected way a
    // cancelled handler unwinds, not an app error worth a stack trace).
    if (cancelledCalls.has(msg.call_id)) return;
    // The caller reads the message of an error that is meant for it (see
    // error-text.ts). In dev mode the developer is the caller and reads all of
    // them.
    const code = typeof err?.code === "string" && err.code.length > 0 ? err.code : null;
    const text = typeof err?.message === "string" ? err.message : "";
    if (hasPublicMessage(err)) {
      send({ type: "error", call_id: msg.call_id, code, message: text || "Handler error" });
      return;
    }
    const reference = errorDigest(err);
    console.error(
      `[functions] unhandled error in ${msg.fn_name} (${msg.call_id}, reference ${reference}):`,
      err,
    );
    const dev = isDevMode() && text.length > 0;
    if (code) {
      send({
        type: "error",
        call_id: msg.call_id,
        code,
        message: dev ? text : hiddenErrorText(err, reference),
      });
    } else {
      send({
        type: "error",
        call_id: msg.call_id,
        code: "HANDLER_ERROR",
        message: dev
          ? `Internal handler error (dev): ${text}${firstStackFrame(err)}`
          : `Internal handler error. Reference: ${reference}`,
      });
    }
  } finally {
    callAborts.delete(msg.call_id);
  }
}

/**
 * The first user-code stack frame of an error, for dev-mode error
 * detail — one frame locates the throw without shipping a whole trace.
 */
function firstStackFrame(err: unknown): string {
  const stack = (err as { stack?: string })?.stack;
  if (typeof stack !== "string") return "";
  const frame = stack
    .split("\n")
    .map((l) => l.trim())
    .find((l) => l.startsWith("at "));
  return frame ? ` [${frame}]` : "";
}

// ---------------------------------------------------------------------------
// Startup: scan functions dir, send ready, then start reader loop
// ---------------------------------------------------------------------------

/**
 * The `.ts` / `.js` modules directly inside `dir`, each with its name (file
 * name without extension) and a loader. A missing directory yields none: a
 * pure-SSR app has no `functions/`, and most apps have no `workflows/`. The
 * runner must still send `ready` and serve renders in that case.
 */
function listModuleFiles(
  dir: string,
  opts: { reportMissing?: boolean } = {},
): Array<{ name: string; file: string; load: () => Promise<any> }> {
  let files: string[];
  try {
    files = readdirSync(dir).filter(
      (f) => f.endsWith(".ts") || f.endsWith(".js"),
    );
  } catch (err) {
    // A missing default directory is normal (see above). Anything else, or
    // a directory the app named explicitly, means its functions would
    // silently not register, so say why.
    const missing = (err as NodeJS.ErrnoException)?.code === "ENOENT";
    if (!missing || opts.reportMissing) {
      console.error(`[functions] Cannot read ${dir}:`, err);
    }
    return [];
  }
  return files.map((file) => ({
    name: basename(file, file.endsWith(".ts") ? ".ts" : ".js"),
    file,
    // A file URL: a bare Windows path ("D:\\app\\x.ts") is not a module
    // specifier everywhere.
    load: () => import(pathToFileURL(join(dir, file)).href),
  }));
}

async function main() {
  // Before any app module loads: a module can print while it is imported.
  fenceStdout();

  const fnDir = process.argv[2] || "./functions";
  // `resolve`, not `join`: an absolute PYLON_FUNCTIONS_DIR (including a
  // Windows drive path) must be used as is, not appended to the cwd.
  const fnDirIsDefault = fnDir === "functions" || fnDir === "./functions";
  const bundle = serverBundle();

  const fnSources = bundle
    ? Object.keys(bundle.functions).map((name) => ({
        name,
        file: `${name} (bundled)`,
        load: bundle.functions[name],
      }))
    : listModuleFiles(resolve(process.cwd(), fnDir), {
        reportMissing: !fnDirIsDefault,
      });

  const { isAgentDefinition, AGENT_MARKER } = await import("./agent");
  let agentsPresent = false;
  for (const { name, file, load } of fnSources) {
    try {
      const mod = await load();
      const def = mod.default as FnDefinition | undefined;
      // Runtime shape check — a misnamed/malformed export should
      // log + skip, not crash the loader. TS narrows `def.handler`
      // as always-defined because the FnDefinition type says so,
      // but at runtime we don't know what the user actually exported.
      const anyDef = def as unknown as Record<string, unknown> | undefined;
      if (
        anyDef &&
        typeof anyDef.type === "string" &&
        typeof anyDef.handler === "function"
      ) {
        if (isAgentDefinition(def)) {
          // The agent loop needs its own registered name (for the
          // AgentRun.agent column + continuation checks) but handlers
          // don't know their filename — inject it post-validation.
          agentsPresent = true;
          const orig = anyDef.handler as (
            ctx: unknown,
            args: Record<string, unknown>,
          ) => unknown;
          anyDef.handler = (ctx: unknown, args: Record<string, unknown>) =>
            orig(ctx, { ...args, __agentName: name });
          void AGENT_MARKER;
        }
        registry.set(name, def as FnDefinition);
      }
    } catch (err) {
      console.error(`[functions] Failed to load ${file}:`, err);
    }
  }

  if (agentsPresent) {
    const { registerAgentInternals } = await import("./agent-internals");
    registerAgentInternals(registry);
  }

  // Workflows: scan the app's workflows/ dir (sibling of functions/).
  // Each file default-exports a `workflow(...)`. Declared names ride the
  // ready handshake so the host registers them with its WorkflowEngine;
  // execution comes back through the implicit internal action below.
  const { isWorkflowDefinition, executeWorkflowSlice } = await import(
    "./workflows"
  );
  type WorkflowDefinition = import("./workflows").WorkflowDefinition;
  const workflowRegistry = new Map<string, WorkflowDefinition>();
  const wfSources = bundle
    ? Object.keys(bundle.workflows).map((name) => ({
        name,
        file: `${name} (bundled)`,
        load: bundle.workflows[name],
      }))
    : listModuleFiles(resolve(process.cwd(), "workflows"));
  for (const { file, load } of wfSources) {
    try {
      const mod = await load();
      const def = mod.default;
      if (isWorkflowDefinition(def)) {
        if (workflowRegistry.has(def.name)) {
          console.error(
            `[workflows] duplicate workflow name "${def.name}" (${file}) — keeping the first`,
          );
          continue;
        }
        workflowRegistry.set(def.name, def);
      } else {
        console.error(
          `[workflows] ${file} has no default-exported workflow(...) — skipped`,
        );
      }
    } catch (err) {
      console.error(`[workflows] Failed to load ${file}:`, err);
    }
  }
  if (workflowRegistry.size > 0) {
    // The host drives every workflow slice through this internal action,
    // so step code gets a full ActionCtx (db, llm, scheduler, idle
    // timeout, cancellation). admin auth + internal: only the host's
    // engine hook may invoke it. timeout 600: one slice is one step —
    // long AGENT steps stream (extending the idle budget); a silent 10
    // minutes is a hang.
    registry.set("__pylon_workflow_run", {
      type: "action",
      internal: true,
      auth: "admin",
      timeout: 600,
      handler: async (ctx: unknown, args: unknown) => {
        const req = args as import("./workflows").WorkflowRunRequest;
        const def = workflowRegistry.get(req.workflow_name);
        if (!def) {
          return {
            action: "fail",
            error: `workflow "${req.workflow_name}" is not registered in this runtime`,
          };
        }
        return executeWorkflowSlice(
          def,
          req,
          ctx as import("./types").ActionCtx,
        );
      },
    } as unknown as FnDefinition);
  }
  const workflows = Array.from(workflowRegistry.values()).map((w) => ({
    name: w.name,
    description: w.description ?? "",
    max_retries:
      typeof w.maxRetries === "number" && w.maxRetries >= 0
        ? Math.floor(w.maxRetries)
        : null,
  }));

  const functions = Array.from(registry.entries()).map(([name, def]) => ({
    name,
    fn_type: def.type,
    args_schema: def.args || null,
    // Whether the function is callable only via runQuery/runMutation/
    // runAction from another function. The Rust router refuses /api/fn
    // requests for internal fns; the Bun runtime here doesn't gate
    // (nested calls go through the same dispatcher).
    internal: def.internal === true,
    // Declarative auth gate, enforced by the Rust router before the
    // handler is invoked. Defaults to "user" when the TS def omits
    // it — secure by default. See `packages/functions/src/define.ts`
    // for the developer-facing AuthMode docs.
    auth: def.auth ?? "user",
    // Per-function call deadline in seconds. Null → the host uses its
    // global PYLON_FN_CALL_TIMEOUT default. Drives both the call deadline
    // and the wedge backstop for this function's worker.
    timeout_secs:
      typeof def.timeout === "number" && def.timeout > 0
        ? Math.floor(def.timeout)
        : null,
  }));
  send({ type: "ready", functions, workflows, raw_responses: true });

  // Belt-and-suspenders against orphaning: if the host dies in a way that
  // somehow leaves our stdin open, we'll have been REPARENTED — our ppid
  // changes (to init or the nearest subreaper). Compare against the ppid we
  // were born with rather than testing `ppid === 1`: in a container the
  // host pylon usually IS PID 1, so every healthy runner is born with
  // ppid 1 and the equality check kills the whole pool in a 2s respawn
  // loop. Unref'd so the watch never keeps us alive on its own.
  const initialPpid = process.ppid;
  const orphanWatch = setInterval(() => {
    if (process.ppid !== initialPpid) process.exit(0);
  }, 2000);
  if (typeof orphanWatch.unref === "function") orphanWatch.unref();

  await readerLoop();

  // readerLoop only returns when stdin hits EOF — i.e. the host (the pylon
  // process that spawned us) is gone. Force-exit. We must NOT rely on the
  // event loop draining on its own: the stdout writer, keep-alive sockets
  // from `fetch`, and Bun's own handles keep the process alive, so every
  // killed `pylon dev` would otherwise orphan its whole bun runner pool.
  process.exit(0);
}

main().catch((err) => {
  console.error("[functions] Fatal error:", err);
  process.exit(1);
});
