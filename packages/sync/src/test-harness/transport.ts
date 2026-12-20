// Fetch + WebSocket mocks that route engine traffic to a TestServer.
//
// We intentionally don't reimplement the wire format here — every
// path the engine actually calls lives in `handle()` and produces
// exactly the JSON shape the engine parses. New engine paths require
// a new branch here (which is the point: forces the harness to stay
// honest about what the engine sends).

import type { Row } from "../types";
import type { TestServer } from "./server";

export interface TransportHandle {
  /** Token the engine is currently sending as Authorization: Bearer */
  currentToken: () => string | undefined;
  /** Set / clear the active token (mirrors localStorage flips). */
  setToken: (token: string | undefined) => void;
  /** Number of `fetch` calls observed — assert against this in
   *  tests that need to confirm "nothing more was requested." */
  fetchCount: () => number;
  /** Number of WS connections opened so far. */
  wsConnectCount: () => number;
  /** Close the most-recently-opened mock WS so the engine sees a
   *  disconnect and schedules reconnect via its backoff. Returns
   *  true if a socket was actually closed, false otherwise. */
  /** Close the newest open socket, as the server would with `code`. */
  closeLatestWs: (code?: number) => boolean;
  /** Tear down the global stubs. */
  restore: () => void;
}

interface MockResponse {
  status: number;
  body: unknown;
  headers?: Record<string, string>;
}

export function installTransport(server: TestServer): TransportHandle {
  let token: string | undefined;
  let fetchCount = 0;
  let wsConnectCount = 0;
  // Track open mock sockets so a test that needs to simulate a
  // server-side disconnect (cluster bounce, autostop) can grab the
  // latest connection and close it. The engine's reconnect loop
  // builds a fresh MockWebSocket on the next attempt; each shows up
  // here in order so the list maps 1:1 to actual connect attempts.
  const openSockets: MockWebSocket[] = [];

  const originalFetch = globalThis.fetch;
  const originalWS = (globalThis as { WebSocket?: unknown }).WebSocket;

  globalThis.fetch = (async (
    input: RequestInfo | URL,
    init?: RequestInit,
  ): Promise<Response> => {
    fetchCount += 1;
    const url = typeof input === "string" ? input : input.toString();
    const method = (init?.method ?? "GET").toUpperCase();
    const authHeader = readAuthHeader(init);
    // If the request didn't include Authorization but our test rig
    // has a "current token", forward it the way the engine actually
    // does. The engine reads from localStorage; we shortcut here
    // because the engine's currentToken() comes from the storage
    // adapter we'd otherwise need to mock.
    const effectiveToken = authHeader ?? token;

    const result = await handle(server, method, url, effectiveToken, init);
    const json = result.body == null ? "" : JSON.stringify(result.body);
    return new Response(json, {
      status: result.status,
      headers: {
        "content-type": "application/json",
        ...(result.headers ?? {}),
      },
    });
  }) as typeof fetch;

  // Minimal WebSocket stub. The engine calls `new WebSocket(url)`,
  // attaches onopen/onmessage/onclose, and posts session-changed +
  // change events. We hand it a controllable EventTarget the
  // TestServer subscribes to.
  class MockWebSocket extends EventTarget {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;
    readyState = 0;
    binaryType: "blob" | "arraybuffer" = "blob";
    url: string;
    protocol = "";
    onopen: ((ev: Event) => void) | null = null;
    onclose: ((ev: Event) => void) | null = null;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    onerror: ((ev: Event) => void) | null = null;
    private unsubscribe: (() => void) | null = null;
    private boundToken: string | undefined;

    constructor(url: string, protocols?: string | string[]) {
      super();
      this.url = url;
      wsConnectCount += 1;
      openSockets.push(this);
      // The engine encodes the token as `bearer.<percent-encoded>` in
      // the WS subprotocol when one is set. Decode it so the harness
      // can route this connection to the right subscriber bucket
      // independently of any localStorage state.
      const protoToken = extractBearerFromProtocols(protocols);
      this.boundToken = protoToken ?? token;
      const auth = server.authContextFor(this.boundToken);
      // Like the real server: the socket opens, then the server
      // registers it for fan-out and sends `sync-ready`.
      const register = () => {
        if (this.readyState !== 1) return;
        if (auth.userId) {
          this.unsubscribe = server.subscribe(auth.userId, (msg) => this.deliver(msg));
        }
        if (server.sendsSyncReady) {
          this.deliver(server.syncReadyOrdered ? { type: "sync-ready", ordered: 1 } : { type: "sync-ready" });
        }
      };
      // Fire onopen on the next microtask so listeners attached
      // synchronously after construction still see it.
      queueMicrotask(() => {
        this.readyState = 1;
        const ev = new Event("open");
        this.dispatchEvent(ev);
        this.onopen?.(ev);
        const gate = server.registrationGate;
        if (gate) void gate.then(register);
        else register();
      });
    }

    private deliver(msg: Record<string, unknown> | string): void {
      const event = new MessageEvent("message", {
        data: typeof msg === "string" ? msg : JSON.stringify(msg),
      });
      this.dispatchEvent(event);
      this.onmessage?.(event);
    }

    send(data: string): void {
      // Capture outbound client messages so tests can assert that
      // `reactive-subscribe`, `crdt-subscribe`, etc., were actually
      // emitted by the engine. The real server would dispatch on
      // these; the harness just records them.
      try {
        const parsed = JSON.parse(data);
        server.recordClientWsMessage(this.boundToken, parsed);
        // Mirror the real server's keepalive reply so tests that run
        // with a short pingIntervalMs / pongTimeoutMs stay healthy.
        if (parsed && typeof parsed === "object" && parsed.type === "ping") {
          queueMicrotask(() => {
            if (this.readyState !== 1) return;
            const event = new MessageEvent("message", {
              data: '{"type":"pong"}',
            });
            this.dispatchEvent(event);
            this.onmessage?.(event);
          });
        }
      } catch {
        server.recordClientWsMessage(this.boundToken, data);
      }
    }

    close(code = 1000): void {
      this.readyState = 3;
      this.unsubscribe?.();
      this.unsubscribe = null;
      const ev = Object.assign(new Event("close"), { code });
      this.dispatchEvent(ev);
      this.onclose?.(ev);
    }
  }
  (globalThis as { WebSocket?: unknown }).WebSocket = MockWebSocket;

  return {
    currentToken: () => token,
    setToken: (t) => {
      token = t;
    },
    fetchCount: () => fetchCount,
    wsConnectCount: () => wsConnectCount,
    closeLatestWs: (code?: number) => {
      // Walk back from the most recent socket to find one that's
      // still open. Older closed sockets get skipped silently.
      for (let i = openSockets.length - 1; i >= 0; i--) {
        const s = openSockets[i];
        if (s.readyState !== 3) {
          s.close(code);
          return true;
        }
      }
      return false;
    },
    restore: () => {
      globalThis.fetch = originalFetch;
      if (originalWS) {
        (globalThis as { WebSocket?: unknown }).WebSocket = originalWS;
      } else {
        delete (globalThis as { WebSocket?: unknown }).WebSocket;
      }
    },
  };
}

function readAuthHeader(init: RequestInit | undefined): string | undefined {
  if (!init?.headers) return undefined;
  const headersInit = init.headers;
  let raw: string | null = null;
  if (headersInit instanceof Headers) {
    raw = headersInit.get("Authorization") ?? headersInit.get("authorization");
  } else if (Array.isArray(headersInit)) {
    for (const [k, v] of headersInit) {
      if (k.toLowerCase() === "authorization") {
        raw = v;
        break;
      }
    }
  } else {
    const h = headersInit as Record<string, string>;
    raw = h.Authorization ?? h.authorization ?? null;
  }
  if (!raw) return undefined;
  return raw.startsWith("Bearer ") ? raw.slice("Bearer ".length) : raw;
}

function extractBearerFromProtocols(
  protocols: string | string[] | undefined,
): string | undefined {
  if (!protocols) return undefined;
  const list = Array.isArray(protocols) ? protocols : [protocols];
  for (const p of list) {
    if (typeof p !== "string") continue;
    if (p.startsWith("bearer.")) {
      try {
        return decodeURIComponent(p.slice("bearer.".length));
      } catch {
        return p.slice("bearer.".length);
      }
    }
  }
  return undefined;
}

async function handle(
  server: TestServer,
  method: string,
  url: string,
  token: string | undefined,
  _init: RequestInit | undefined,
): Promise<MockResponse> {
  // /api/auth/me — cheap auth context probe. Engine expects snake_case
  // keys here (user_id / tenant_id / is_admin); the TestServer holds
  // them as camelCase internally so we re-key on the way out.
  if (url.endsWith("/api/auth/me") && method === "GET") {
    const ctx = server.authContextFor(token);
    return {
      status: 200,
      body: {
        user_id: ctx.userId,
        tenant_id: ctx.tenantId,
        is_admin: ctx.isAdmin,
        roles: ctx.roles,
      },
    };
  }

  // /api/sync/pull?since=N — incremental change pull.
  if (url.includes("/api/sync/pull") && method === "GET") {
    const primed = server.consumeNextPullStatus();
    if (primed) {
      return {
        status: primed,
        body: { error: { code: "RESYNC_REQUIRED" } },
      };
    }
    server.pullUrls.push(url);
    const since = Number(new URL(url, "http://test").searchParams.get("since") ?? "0");
    if (server.stuckPulls && since > 0) {
      return {
        status: 200,
        body: { changes: [], cursor: { last_seq: since }, has_more: true },
      };
    }
    if (server.snapshotMode) {
      const params = new URL(url, "http://test").searchParams;
      const after = params.get("snapshot_after");
      const limit = Number(params.get("limit") ?? "1000");
      const snapshotOk = params.get("snapshot_ok") === "1";
      if (since === 0 || after !== null || (snapshotOk && server.farBehind(since))) {
        return { status: 200, body: server.snapshotPage(token, Number(after ?? "0"), limit) };
      }
    }
    // Cluster-divergence sim: a delta pull lands on an instance that
    // can't serve our cursor → 410. A snapshot (since=0) still succeeds.
    if (since > 0 && server.force410OnDelta) {
      return {
        status: 410,
        body: { error: { code: "RESYNC_REQUIRED" } },
      };
    }
    // Snapshot pagination sim (since=0). A primed from-0 pull returns an
    // already-URL-encoded `snapshot_after` continuation (page 1); the resume
    // request (page 2) carries it back and gets the final page. The regression
    // guard lives in the TEST, which inspects the captured page-2 URL: the client
    // must echo the cursor VERBATIM, not re-encode it (double-encoding broke the
    // server's single url_decode and restarted the snapshot forever).
    if (since === 0) {
      const hasResume = url.includes("snapshot_after=");
      if (!hasResume) {
        const token = server.consumeSnapshotAfter();
        if (token) {
          const resp = await server.pull(token, since);
          return { status: 200, body: { ...resp, snapshot_after: token } };
        }
      }
      // Resume page (or no pagination primed): fall through to a normal,
      // terminating snapshot (no snapshot_after → client exits the loop).
    }
    const resp = await server.pull(token, since);
    // The answer is fixed; changes made in this hook are not in it.
    await server.afterPull?.();
    // Delta paging sim: slice to `deltaPageSize` events with a real
    // per-page cursor + has_more, like the production DELTA_BATCH_LIMIT.
    if (
      since > 0 &&
      server.deltaPageSize != null &&
      resp.changes.length > server.deltaPageSize
    ) {
      const page = resp.changes.slice(0, server.deltaPageSize);
      return {
        status: 200,
        body: {
          changes: page,
          cursor: { last_seq: page[page.length - 1]!.seq },
          has_more: true,
        },
      };
    }
    // One-shot has_more on a delta pull → drives the tail-pull recursion.
    if (since > 0 && server.consumeNextPullHasMore()) {
      return { status: 200, body: { ...resp, has_more: true } };
    }
    return { status: 200, body: resp };
  }

  // /api/entities/<E>/cursor — policy-filtered list for reconcile.
  const cursorMatch = url.match(/\/api\/entities\/([^/?]+)\/cursor/);
  if (cursorMatch && method === "GET") {
    const entity = cursorMatch[1]!;
    const rows: Row[] = await server.listEntityRows(entity, token);
    return {
      status: 200,
      body: { data: rows, next_cursor: null, has_more: false },
    };
  }

  // /api/sync/push — accept ops from optimistic mutations.
  if (url.endsWith("/api/sync/push") && method === "POST") {
    server.pushRequestCount += 1;
    // The session check runs before any op is looked at, as on the real
    // server (crates/router `handle_push`).
    {
      const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : null;
      const refused = server.sessionCheck(token, body?.expect);
      if (refused) {
        const changes = Array.isArray(body?.changes) ? body.changes : [];
        for (const c of changes) server.refusedPushKeys.push(`${c.entity}/${c.row_id}`);
        return refused;
      }
    }
    // Record which ops were pushed so a test can assert a specific
    // mutation reached the server (not just "some push happened").
    try {
      const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : null;
      const changes = Array.isArray(body?.changes) ? body.changes : [];
      for (const c of changes) {
        if (c && typeof c.entity === "string" && typeof c.row_id === "string") {
          server.receivedPushKeys.push(`${c.entity}/${c.row_id}`);
          server.receivedPushes.push({
            entity: c.entity,
            rowId: c.row_id,
            data: c.data,
            userId: server.authContextFor(token).userId,
          });
        }
      }
    } catch {
      /* body not JSON / no changes — count still recorded above */
    }
    if (server.pushGate) await server.pushGate;
    const outcome = server.consumeNextPushOutcome();
    if (outcome?.kind === "network") {
      // Reject like a real offline fetch: no HTTP status → the engine
      // classifies it as TRANSIENT (keep pending, retry).
      throw new Error("simulated network failure (offline)");
    }
    if (outcome?.kind === "status") {
      return {
        status: outcome.status,
        body: { error: { code: "PUSH_REJECTED" } },
      };
    }
    if (outcome?.kind === "inFlight") {
      // Another push with the same op ids is still running on the server.
      const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : null;
      const ops: Array<{ op_id?: string }> = Array.isArray(body?.changes) ? body.changes : [];
      return {
        status: 200,
        body: {
          applied: 0,
          errors: [],
          results: ops.map((c) => ({ op_id: c.op_id, status: "pending" })),
          cursor: { last_seq: server.currentSeq() },
        },
      };
    }
    // Apply the ops like the real server: rows + change log + fan-out,
    // and answer with the per-op `results[]` shape the engine maps by
    // op_id. A stub that applied nothing left every pushed mutation
    // pending and the server's own echo of the write never existed.
    let changes: Array<{
      entity: string;
      row_id: string;
      kind: "insert" | "update" | "delete";
      data?: Record<string, unknown>;
      op_id?: string;
    }> = [];
    try {
      const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : null;
      changes = Array.isArray(body?.changes) ? body.changes : [];
    } catch {
      changes = [];
    }
    const results = changes.map((c) => server.applyPushedChange(c));
    const applied = results.filter((r) => r.status === "applied").length;
    const maxApplied = results.reduce((m, r) => Math.max(m, r.seq ?? 0), 0);
    return {
      status: 200,
      body: {
        applied,
        errors: results.filter((r) => r.status === "error").map((r) => r.error?.message ?? "rejected"),
        results,
        cursor: { last_seq: server.currentSeq() },
        max_applied_seq: maxApplied > 0 ? maxApplied : undefined,
      },
    };
  }

  // File uploads: /api/files/init, the PUT to the returned URL, and
  // /api/files/confirm (see TestServer.files).
  if (url.endsWith("/api/files/init") && method === "POST") {
    const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : {};
    const refused = server.sessionCheck(token, body?.expect);
    if (refused) {
      server.refusedUploads += 1;
      return refused;
    }
    return server.files.init(token, body);
  }
  const put = url.match(/\/api\/files\/local-put\/([^/?]+)$/);
  if (put && method === "PUT") {
    const bytes = _init?.body instanceof Blob ? await _init.body.arrayBuffer() : _init?.body;
    if (server.files.putGate) await server.files.putGate;
    return server.files.put(put[1]!, bytes);
  }
  if (url.endsWith("/api/files/confirm") && method === "POST") {
    const body = typeof _init?.body === "string" ? JSON.parse(_init.body) : {};
    return server.files.confirm(token, body.assetId);
  }

  // Anything else: 404 with a clear error so test failures point
  // at the exact missing route rather than a generic JSON parse.
  return {
    status: 404,
    body: { error: { code: "TEST_HARNESS_UNHANDLED", path: url, method } },
  };
}
