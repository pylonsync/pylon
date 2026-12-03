// ---------------------------------------------------------------------------
// Shared client HTTP transport.
//
// One helper that every browser-side Pylon call funnels through:
// `pylonFetch(config, path, init)`. Consistently handles:
//
//  - base URL resolution (config.baseUrl, falling back to
//    window.location.origin on the browser when omitted)
//  - bearer token attachment (config.token or token-getter callback)
//  - `credentials: "include"` for cookie-auth apps
//  - request-body JSON serialization (when `init.json` is set)
//  - response JSON parsing with structured error envelope:
//      { error: { code, message } }
//  - non-JSON error bodies (HTML proxy pages, empty 204s) → synthetic
//    Error with status + code
//  - X-Pylon-Change-Seq response header surfaced via the optional
//    `onChangeSeq` callback (so callers can trigger catch-up pulls
//    when a mutation's seq exceeds their local cursor)
//  - X-Pylon-Bearer-Rejected response header surfaced via the optional
//    `onBearerRejected` callback (so the owner of a stored token can
//    clear a token the server no longer accepts)
//
// Streaming + raw-binary callers (file uploads, SSE) bypass the
// JSON-parse step but reuse the URL/auth/credentials logic via
// `buildRequest`.
// ---------------------------------------------------------------------------

/**
 * What every caller of `pylonFetch` must supply. The SyncEngine
 * passes its own config; the React free helpers pass a lightweight
 * shim built from `getBaseUrl()` + `currentAuthToken()`.
 */
export interface TransportConfig {
  baseUrl?: string;
  /** Static bearer token. Use `getToken` if the token can change. */
  token?: string;
  /** Lazy bearer-token resolver — called per request. Use this when
   *  the token can be rotated mid-session (refresh, session-changed).
   *  Returning null/undefined means "no auth header"; cookie-auth
   *  apps rely on `credentials: "include"` instead. */
  getToken?: () => string | null | undefined;
  /** Invoked with the value of the X-Pylon-Change-Seq response
   *  header when the server sets one. Returning a Promise pauses no
   *  one — the transport doesn't await it. */
  onChangeSeq?: (seq: number) => void;
  /** Invoked with the bearer token a request sent when the server answers
   *  with `X-Pylon-Bearer-Rejected: 1`: the server resolved the token to no
   *  one (unknown, expired, or revoked). The code that stored the token
   *  clears it here, so later requests stop sending it. */
  onBearerRejected?: (token: string) => void;
}

/** Response header the server sets when the request's bearer token resolved
 *  to no one. Lower case, as `Headers.get` matches without case. */
export const BEARER_REJECTED_HEADER = "x-pylon-bearer-rejected";

/** True when the server marked the bearer token the request sent as rejected. */
export function bearerRejected(res: Response): boolean {
  return res.headers?.get?.(BEARER_REJECTED_HEADER) === "1";
}

/**
 * Remove a token the server rejected from `storage`, together with its
 * `:userId` sibling. Only removes it when `key` still holds that exact token,
 * so a sign-in that wrote a new token while the request was in flight keeps
 * its token.
 *
 * The default unprefixed key `pylon_token` is left alone. Every app on an
 * origin that has no `appName` shares it, so the token can belong to another
 * app. Returns true when the token was removed.
 */
export function clearRejectedToken(
  storage: { get(key: string): string | null; remove(key: string): void },
  key: string,
  token: string,
): boolean {
  if (key === "pylon_token") return false;
  try {
    if (storage.get(key) !== token) return false;
    storage.remove(key);
    if (key.endsWith(":token")) storage.remove(key.replace(/:token$/, ":userId"));
    return true;
  } catch {
    // Storage can throw (Safari private mode). The token stays; the server
    // keeps answering with the session cookie.
    return false;
  }
}

/**
 * Per-call init shape. Mirrors the standard `RequestInit` but
 * normalizes the two body shapes (JSON-encode-this vs raw-pass-
 * through) into separate fields so callers don't have to remember
 * to set Content-Type.
 */
export interface PylonRequestInit {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  /** When set, JSON-stringified into the body and Content-Type
   *  defaults to application/json. */
  json?: unknown;
  /** Raw body — passed through to fetch unchanged. Use this for file
   *  uploads (Blob, ArrayBuffer, FormData). */
  body?: BodyInit;
  /** Extra headers. Caller-supplied keys win against the transport's
   *  defaults. */
  headers?: Record<string, string>;
  /** Override the request's Accept header (useful for SSE streams). */
  accept?: string;
  /** AbortController signal for cancellation. */
  signal?: AbortSignal;
  /** Per-request timeout in ms. `pylonFetch` defaults to 30_000ms so a
   *  half-open mobile/proxy socket cannot hang forever; pass `0` to
   *  disable. `pylonFetchRaw` only applies a timeout when explicitly
   *  set (streaming SSE callers remain unbounded by default). */
  timeoutMs?: number;
  /** Let the request outlive the page (fetch `keepalive`). The body must
   *  stay under the browser's 64 KB keepalive limit. */
  keepalive?: boolean;
}

/** Default timeout for non-streaming `pylonFetch` requests (ms). */
export const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

/** Run `fn` with an AbortSignal that aborts after `timeoutMs` (when > 0)
 *  and forwards any caller-supplied `outerSignal`. Always clears the
 *  timer in `finally` so no dangling timers remain. */
export async function withTimeoutSignal<T>(
  timeoutMs: number | undefined,
  outerSignal: AbortSignal | undefined,
  fn: (signal: AbortSignal | undefined) => Promise<T>,
): Promise<T> {
  const effectiveTimeout =
    typeof timeoutMs === "number" && timeoutMs > 0 ? timeoutMs : 0;
  if (!effectiveTimeout) {
    return fn(outerSignal);
  }
  const controller = new AbortController();
  const onOuterAbort = () => controller.abort(outerSignal?.reason);
  if (outerSignal) {
    if (outerSignal.aborted) {
      controller.abort(outerSignal.reason);
    } else {
      outerSignal.addEventListener("abort", onOuterAbort, { once: true });
    }
  }
  const timer = setTimeout(() => {
    const err = new Error(`Request timed out after ${effectiveTimeout}ms`);
    err.name = "TimeoutError";
    controller.abort(err);
  }, effectiveTimeout);
  try {
    return await fn(controller.signal);
  } finally {
    clearTimeout(timer);
    if (outerSignal) {
      outerSignal.removeEventListener("abort", onOuterAbort);
    }
  }
}

/**
 * Resolve the base URL. Browser-side fallback to
 * `window.location.origin` matches the SDK contract: when
 * `configureClient` was called with no baseUrl, calls go to the
 * current document's origin so dev + prod work without env
 * gymnastics.
 */
export function resolveBaseUrl(config: TransportConfig): string {
  if (config.baseUrl) return config.baseUrl.replace(/\/+$/, "");
  if (typeof window !== "undefined" && window.location?.origin) {
    return window.location.origin;
  }
  return "";
}

/**
 * Assemble fetch URL + RequestInit. Exposed for streaming / raw-
 * response callers (SSE, file upload) that need to handle the
 * Response themselves but want the transport's auth + credentials +
 * URL logic.
 */
export function buildRequest(
  config: TransportConfig,
  path: string,
  init: PylonRequestInit = {},
): { url: string; init: RequestInit; token?: string } {
  const base = resolveBaseUrl(config);
  const url = `${base}${path}`;
  const headers: Record<string, string> = { ...(init.headers ?? {}) };
  // Auth: explicit getToken wins over static token. Either may be
  // null/undefined — cookie-auth apps rely solely on credentials.
  const token = config.getToken?.() ?? config.token ?? undefined;
  if (token) headers["Authorization"] = `Bearer ${token}`;
  if (init.accept) headers["Accept"] = init.accept;
  let body: BodyInit | undefined = init.body;
  if (init.json !== undefined) {
    if (!headers["Content-Type"]) headers["Content-Type"] = "application/json";
    body = JSON.stringify(init.json);
  }
  return {
    url,
    token: token || undefined,
    init: {
      method: init.method ?? (body !== undefined ? "POST" : "GET"),
      headers,
      // `credentials: "include"` is mandatory for cookie-auth apps.
      // Bearer-auth apps don't care (no cookie to send) so the cost
      // is the same. Browser CORS rules require the server to set
      // `Access-Control-Allow-Credentials: true` and a specific
      // origin (not `*`) for the cookie to be sent — Pylon's CORS
      // middleware does this by default.
      credentials: "include",
      body,
      signal: init.signal,
      ...(init.keepalive ? { keepalive: true } : {}),
    },
  };
}

/** Error thrown by `pylonFetch` for non-2xx responses. Carries the
 *  status + structured error code + the parsed JSON body (if any). */
export class PylonHttpError extends Error {
  status: number;
  code?: string;
  body?: unknown;
  constructor(message: string, status: number, code?: string, body?: unknown) {
    super(message);
    this.name = "PylonHttpError";
    this.status = status;
    this.code = code;
    this.body = body;
  }
}

/**
 * The canonical client HTTP call. Returns the parsed JSON body on
 * 2xx. Throws `PylonHttpError` on non-2xx. Empty 204 bodies parse
 * as `null`.
 *
 * Surfaces `X-Pylon-Change-Seq` via `config.onChangeSeq` so the
 * SyncEngine can fire a catch-up pull when a mutation's seq is
 * ahead of its local cursor — matches the
 * `requestWithChangeSync` shape but lifts the logic out of the
 * engine so React free helpers (`callFn`, `apiRequest`) get it too.
 */
export async function pylonFetch<T = unknown>(
  config: TransportConfig,
  path: string,
  init: PylonRequestInit = {},
): Promise<T> {
  const { url, init: req, token } = buildRequest(config, path, init);
  const timeoutMs = init.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  const { res, text } = await withTimeoutSignal(
    timeoutMs,
    init.signal,
    async (signal) => {
      const response = await fetch(url, { ...req, signal });
      reportBearerVerdict(config, response, token);
      const bodyText = await response.text();
      return { res: response, text: bodyText };
    },
  );
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      // Non-JSON body — proxy HTML error page, etc. Fall through;
      // the !res.ok branch synthesizes a useful error.
    }
  }
  // Surface change-seq for catch-up logic. Best-effort: a malformed
  // header doesn't fail the request.
  if (config.onChangeSeq) {
    const header = res.headers.get("x-pylon-change-seq");
    if (header) {
      const seq = Number.parseInt(header, 10);
      if (Number.isFinite(seq) && seq > 0) {
        config.onChangeSeq(seq);
      }
    }
  }
  if (!res.ok) {
    const err = parsed as { error?: { code?: string; message?: string } } | null;
    const message =
      err?.error?.message ??
      `${req.method ?? "GET"} ${path} failed: ${res.status}`;
    throw new PylonHttpError(message, res.status, err?.error?.code, parsed);
  }
  return parsed as T;
}

/**
 * Streaming variant — returns the raw `Response` so callers can read
 * `.body` (SSE), `.blob()` (file download), etc. Bypasses JSON
 * parsing but keeps the URL + auth + credentials logic.
 *
 * Caller is responsible for status checking and the
 * X-Pylon-Change-Seq callback (we don't read the response without
 * the caller's involvement).
 */
export async function pylonFetchRaw(
  config: TransportConfig,
  path: string,
  init: PylonRequestInit = {},
): Promise<Response> {
  const { url, init: req, token } = buildRequest(config, path, init);
  const res = await withTimeoutSignal(
    init.timeoutMs,
    init.signal,
    (signal) => fetch(url, { ...req, signal }),
  );
  reportBearerVerdict(config, res, token);
  return res;
}

/** Call `config.onBearerRejected` when the server rejected the token sent. */
function reportBearerVerdict(
  config: TransportConfig,
  res: Response,
  token: string | undefined,
): void {
  if (token && config.onBearerRejected && bearerRejected(res)) {
    config.onBearerRejected(token);
  }
}
