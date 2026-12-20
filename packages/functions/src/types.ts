/**
 * Type definitions for the function system.
 */
import type { RawResponse, RawResponseInit } from "./response";

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

/**
 * Declarative auth requirement for a function. The framework
 * enforces this BEFORE the handler runs — if the caller doesn't
 * meet the bar, the request rejects with a typed error and the
 * handler is never invoked.
 *
 * Functions default to `"user"` (signed-in required) when this
 * field is omitted. That's the secure-by-default position: a
 * forgotten `if (!ctx.auth.userId)` check never leaks data,
 * because the runtime made the check before the handler ran.
 *
 * Modes:
 * - `"public"` — anyone, including unauthenticated callers. Use
 *   for healthchecks, landing-page form submits, intentionally-open
 *   webhooks. Must be explicit; never the default.
 * - `"guest"` — anonymous-with-stable-id sessions count, plus
 *   any authenticated user. Use for cart-style pre-login state.
 * - `"user"` — a real signed-in user (default). Guest sessions
 *   are rejected. Inside the handler, `ctx.auth.userId` is
 *   narrowed from `string | null` to `string` so the redundant
 *   null check can be dropped.
 * - `"admin"` — `ctx.auth.isAdmin === true`. Use for ops
 *   endpoints exposed via `/api/fn/...`.
 */
export type AuthMode = "public" | "guest" | "user" | "admin";

/**
 * `userId` shape narrows based on the function's declared auth
 * requirement. `auth: "user"` and `auth: "admin"` both guarantee
 * a real signed-in user, so the handler sees a non-null string.
 * `auth: "public"` and `auth: "guest"` allow anonymous callers,
 * so the handler must keep checking.
 */
export type AuthRequirement = "required" | "optional";

export interface AuthInfo<R extends AuthRequirement = "optional"> {
  userId: R extends "required" ? string : string | null;
  isAdmin: boolean;
  /** Active tenant id (selected organization) for multi-tenant apps.
   *  Null when the session hasn't selected one. */
  tenantId: string | null;
  /** Exact role slugs for the active organization/session. Custom roles do
   *  not imply `member` or `admin`; compare explicitly or use
   *  `ctx.requireMember` for an authoritative membership lookup. */
  roles: string[];
  /**
   * True for an anonymous guest session. `userId` is set for these — a
   * stable id, not an account — so `userId != null` alone does not mean
   * the caller is signed in. `auth: "user"` and `auth: "admin"` handlers
   * never see a guest; `auth: "public"` and `auth: "guest"` do.
   *
   * Check it wherever the answer depends on the caller having an account
   * they can sign back into: entitlements, purchases, anything keyed to
   * identity rather than to a device.
   */
  isGuest: boolean;
  /**
   * Promote the call's auth context after the handler has done its
   * own authentication check (HMAC signature verification on a
   * webhook, JWT validation, custom token check). Used by webhook
   * receivers — they're necessarily public (external systems POST
   * to them) but want to schedule internal:true workers after
   * they've proven the request came from a trusted source.
   *
   * The framework does NOT verify the developer actually checked
   * anything before calling this — that's on you. The `reason` is
   * mandatory and gets logged at INFO with the function name so
   * every elevation is auditable.
   *
   * ```ts
   * // Github webhook example:
   * const ok = await verifyGithubSignature(secret, rawBody, sig);
   * if (!ok) throw ctx.error("INVALID_SIGNATURE", "bad sig");
   * await ctx.auth.elevate({
   *   admin: true,
   *   reason: "github webhook hmac verified",
   * });
   * // Now this works — caller_is_admin=true for the gate:
   * await ctx.scheduler.runAfter(0, "deployProject", { deploymentId });
   * ```
   *
   * After calling `elevate({ admin: true })`, `auth.isAdmin` is also
   * mutated to true locally so subsequent reads in the same handler
   * see the new value.
   */
  elevate(options: { admin: boolean; reason: string }): Promise<void>;
  /**
   * A fresh access token for a user's linked account with an OAuth or
   * OIDC provider, so server code can call the provider's API as that
   * person. `provider` is the provider id: `"google"`, `"github"`, or the
   * `<name>` of a `PYLON_OAUTH_<NAME>_OIDC_ISSUER` provider.
   *
   * When the stored token expires within 60 seconds, Pylon refreshes it
   * first and saves the new tokens (the provider may rotate the refresh
   * token). Refreshes of one account are serialized within a process.
   *
   * - Defaults to the caller. `userId` names another user; that needs an
   *   `internal: true` action or one that called `ctx.auth.elevate`.
   * - Returns `null` when the user has no account with that provider.
   * - Throws `REAUTH_REQUIRED` when the token cannot be refreshed: there
   *   is no refresh token, it expired, or the provider refused it. The
   *   user must sign in with the provider again. A stale token is never
   *   returned.
   * - Throws `PROVIDER_UNAVAILABLE` when the provider could not be reached
   *   or answered with a server error. Retrying can succeed.
   *
   * Actions only. An app signing in against a Pylon identity provider
   * asks for `offline_access` (refresh tokens) on its own. For other OIDC
   * providers, add it with `PYLON_OAUTH_<NAME>_SCOPES`.
   *
   * ```ts
   * const t = await ctx.auth.providerToken("stack0");
   * if (!t) throw ctx.error("NOT_LINKED", "Sign in with Stack0 first.");
   * await fetch("https://cloud.stack0.dev/api/fn/whoami", {
   *   headers: { Authorization: `Bearer ${t.accessToken}` },
   * });
   * ```
   */
  providerToken(
    provider: string,
    opts?: { userId?: string },
  ): Promise<ProviderToken | null>;
  /**
   * Resolve an access token that THIS app issued as an OIDC provider
   * (`PYLON_OIDC_ISSUER` is set and other apps sign in against it).
   * Another app sends the token to prove which person it acts for.
   *
   * Returns `null` for an unknown, expired, or revoked token, and for a
   * refresh token. Throws `OIDC_NOT_CONFIGURED` when this app is not an
   * OIDC provider. Available in actions and mutations.
   *
   * ```ts
   * const bearer = ctx.request?.headers["authorization"]?.replace(/^Bearer /, "");
   * const who = bearer ? await ctx.auth.verifyOidcToken(bearer) : null;
   * if (!who || who.clientId !== "studio") throw ctx.error("UNAUTHENTICATED", "Bad token.");
   * ```
   */
  verifyOidcToken(token: string): Promise<VerifiedOidcToken | null>;
}

/** Result of {@link AuthInfo.providerToken}. */
export interface ProviderToken {
  accessToken: string;
  /** Unix seconds when `accessToken` expires. `null` when the provider
   *  issues tokens that do not expire. */
  expiresAt: number | null;
  /** Space-separated scopes the provider granted, when it said. */
  scope: string | null;
}

/** Result of {@link AuthInfo.verifyOidcToken}. */
export interface VerifiedOidcToken {
  /** The user the token was issued for, in this app. */
  userId: string;
  /** The OIDC client (the other app) the token was issued to. */
  clientId: string;
  scopes: string[];
  /** Unix seconds when the token expires. */
  expiresAt: number;
}

// ---------------------------------------------------------------------------
// Database — read operations
// ---------------------------------------------------------------------------

/** The direction of one sort field. */
export type OrderDirection = "asc" | "desc";

/**
 * A query's `$order`: one field, `{ createdAt: "desc" }`, or several fields
 * in priority order, `[{ startsAt: "asc" }, { id: "asc" }]`. An object with
 * more than one field is rejected with `INVALID_ORDER`, because the server
 * does not keep an object's key order. Use the array form for two or more
 * fields.
 */
export type OrderSpec = Record<string, OrderDirection> | Array<Record<string, OrderDirection>>;

/**
 * A `ctx.db.query` filter. A field takes a value (equality) or operators
 * (`$gt`, `$gte`, `$lt`, `$lte`, `$not`, `$in`, `$like`).
 */
export type QueryFilter = Record<string, unknown> & {
  $order?: OrderSpec;
  $limit?: number;
  $offset?: number;
  $search?: string;
};

export interface DbReader {
  /**
   * Escape hatch: same surface as `ctx.db` but operations bypass
   * the framework's caller-aware policy gate (gated by
   * `PYLON_STRICT_FN_POLICIES=1`, Phase 2). Use sparingly, only
   * in code that runs from a trusted server-internal context —
   * webhook receivers (after signature verification), scheduled
   * cron sweeps, admin tooling. The plain `ctx.db.*` reads
   * already work for the caller's-own-data case; `ctx.db.unsafe`
   * is the answer when you genuinely need cross-tenant or
   * cross-user reads.
   *
   * Every call should carry a justifying comment per codebase
   * convention. A future `pylon lint` rule will flag bare
   * `ctx.db.unsafe.*` without a comment immediately above.
   *
   * Required on the type (every runtime since v0.3.161 ships it) —
   * but absent on the unsafe surface itself, so `ctx.db.unsafe.unsafe`
   * is a compile error rather than a runtime undefined.
   */
  unsafe: Omit<DbReader, "unsafe">;

  /** Get a single row by ID. Returns null if not found. */
  get(entity: string, id: string): Promise<Record<string, unknown> | null>;

  /** List all rows for an entity. */
  list(entity: string): Promise<Record<string, unknown>[]>;

  /** Lookup a row by a field value (e.g., email). */
  lookup(
    entity: string,
    field: string,
    value: string
  ): Promise<Record<string, unknown> | null>;

  /** Query with filters ($gt, $lt, $in, $like, $order, $limit, etc.). */
  query(
    entity: string,
    filter: QueryFilter
  ): Promise<Record<string, unknown>[]>;

  /**
   * Count the rows that match a filter, in the database. No row is loaded,
   * and the 10,000-row limit of `query` does not apply. The filter takes
   * the operators of `query`; `$order`, `$limit` and `$offset` are ignored.
   *
   * ```ts
   * const open = await ctx.db.count("Report", { status: "open" });
   * const all = await ctx.db.count("Report");
   * ```
   *
   * Under `strictPolicies`, the caller needs a read policy that allows
   * every row of the entity, because a count cannot be checked row by row.
   * Not available on a page's `serverData`; call it from a function.
   */
  count(entity: string, filter?: QueryFilter): Promise<number>;

  /** Execute a graph query with nested relation includes. */
  queryGraph(
    query: Record<string, unknown>
  ): Promise<Record<string, unknown>>;

  /**
   * Faceted full-text search against an entity that declares a
   * `search:` config. Mirrors the typed-client `client.search()` /
   * the HTTP `/api/search/<entity>` shape.
   *
   * ```ts
   * const result = await ctx.db.search("Product", {
   *   query: "rust async",
   *   filters: { brand: "Atlas" },
   *   facets: ["category"],
   *   page: 0,
   *   pageSize: 20,
   * });
   * ```
   *
   * Returns `{ hits, facetCounts, total, tookMs }`. Throws on
   * entities without a `search:` config (`SEARCH_NOT_CONFIGURED`).
   */
  search(
    entity: string,
    query: Record<string, unknown>
  ): Promise<SearchResult>;

  /**
   * Exact k-nearest-neighbor search over a `field.vector(dims)` field.
   * Cosine similarity by default (`metric: "dot" | "l2"` to change);
   * hits come back best-first with the full row on `doc` (vector
   * fields stripped — re-fetch by id if you need the embedding).
   *
   * Available wherever `ctx.db` is — queries and mutations. Actions
   * have no `ctx.db`: embed there, then `ctx.runQuery` a query that
   * searches with the vector.
   *
   * ```ts
   * // In a query: the vector arrives as an arg (an action embedded it).
   * const { hits } = await ctx.db.vectorSearch("Doc", {
   *   field: "embedding",
   *   vector,
   *   limit: 5,
   *   filter: { status: "published" },   // equality / IN pre-filter
   * });
   * ```
   *
   * Exact scan, not ANN: every non-NULL embedding is scored. Fine to
   * ~100k rows per entity; past that, a dedicated vector store wins.
   * Throws `VECTOR_FIELD_NOT_FOUND` when `field` isn't a vector field
   * and `INVALID_QUERY` on dimension mismatch or bad filters.
   */
  vectorSearch(
    entity: string,
    query: VectorSearchQuery
  ): Promise<VectorSearchResult>;

  /**
   * Cursor-paginated list. Pass `cursor` from a previous page's `nextCursor`
   * to continue; pass `null` for the first page.
   *
   * ```ts
   * const { page, nextCursor, isDone } =
   *   await ctx.db.paginate("Order", { cursor: null, numItems: 50 });
   * ```
   *
   * `numItems` is clamped to [1, 1000]; the server honors the clamp.
   */
  paginate(
    entity: string,
    opts: { cursor: string | null; numItems: number }
  ): Promise<PaginationResult>;
}

/** Result shape for [`DbReader.paginate`]. */
export interface PaginationResult<T = Record<string, unknown>> {
  /** Rows in this page. */
  page: T[];
  /** Cursor to pass to the next `paginate` call. `null` when exhausted. */
  nextCursor: string | null;
  /** True when there are no more rows after this page. */
  isDone: boolean;
}

/** Result shape for [`DbReader.search`]. */
export interface SearchResult<T = Record<string, unknown>> {
  /** Ranked (or sorted) hit rows. */
  hits: T[];
  /** `{facet_name: {value: count}}` — counts excluded for the
   *  active filter on the same facet (standard exclusion pattern). */
  facetCounts: Record<string, Record<string, number>>;
  /** Total hit count before pagination. */
  total: number;
  /** Milliseconds spent in the search engine. */
  tookMs: number;
}

/** Request shape for [`DbReader.vectorSearch`]. */
export interface VectorSearchQuery {
  /** The `vector(dims)` field to search. */
  field: string;
  /** Query embedding; length must equal the field's declared dims. */
  vector: number[];
  /** Max hits. Default 10, capped at 200. */
  limit?: number;
  /** Similarity metric. Default "cosine" (higher = closer);
   *  "dot" (higher = closer); "l2" (Euclidean distance, lower = closer). */
  metric?: "cosine" | "dot" | "l2";
  /** Equality pre-filter applied in SQL before scoring. A plain value
   *  means equality; an array means SQL `IN`; `null` means IS NULL. */
  filter?: Record<string, unknown>;
}

/** Result shape for [`DbReader.vectorSearch`]. */
export interface VectorSearchResult<T = Record<string, unknown>> {
  /** Best-first hits for the chosen metric. */
  hits: Array<{ id: string; score: number; doc: T }>;
  /** Milliseconds spent scanning + scoring. */
  tookMs: number;
}

// ---------------------------------------------------------------------------
// Database — write operations (extends read)
// ---------------------------------------------------------------------------

export interface DbWriter extends DbReader {
  /**
   * Escape hatch — same shape as [`DbReader.unsafe`] but with the
   * write surface (insert/update/delete/link/unlink/advisoryLock).
   * Overrides the inherited read-only `unsafe` from DbReader.
   */
  unsafe: Omit<DbWriter, "unsafe">;

  /** Insert a new row. Returns the generated ID. */
  insert(entity: string, data: Record<string, unknown>): Promise<string>;

  /** Update a row by ID. Returns true if the row existed. */
  update(
    entity: string,
    id: string,
    data: Record<string, unknown>
  ): Promise<boolean>;

  /**
   * Insert many rows of one entity. Returns their IDs, in order. Same
   * result as calling `insert` per row, with fewer database round trips:
   * use it for imports and other loops that write many rows. When a row
   * fails, the call throws; let the error end the mutation so it rolls
   * back.
   */
  insertMany(entity: string, rows: Record<string, unknown>[]): Promise<string[]>;

  /**
   * Update many rows of one entity. Returns, per row and in order, true if
   * the row existed. Same result as calling `update` per row, with fewer
   * database round trips. When a row fails, the call throws; let the error
   * end the mutation so it rolls back.
   */
  updateMany(
    entity: string,
    rows: { id: string; data: Record<string, unknown> }[]
  ): Promise<boolean[]>;

  /** Delete a row by ID. Returns true if the row existed. */
  delete(entity: string, id: string): Promise<boolean>;

  /** Link two entities via a relation. */
  link(
    entity: string,
    id: string,
    relation: string,
    targetId: string
  ): Promise<boolean>;

  /** Unlink a relation (set FK to null). */
  unlink(entity: string, id: string, relation: string): Promise<boolean>;

  /**
   * Acquire a transaction-scoped advisory lock on `key`. Held until
   * the mutation tx commits or rolls back. Two concurrent mutations
   * holding the same key serialize on Postgres; on SQLite this is a
   * noop because writers are already serialized at the connection
   * level.
   *
   * Use this to close TOCTOU windows on quota / uniqueness checks:
   * call `advisoryLock` BEFORE the count query so the second tx
   * blocks on the first's commit before observing state.
   *
   * Example:
   * ```ts
   * await ctx.db.advisoryLock(`org_count:${ctx.auth.userId}`);
   * const orgs = await ctx.db.query("Organization", { createdBy: userId });
   * if (orgs.length >= cap) throw ctx.error("QUOTA_EXCEEDED", "...");
   * await ctx.db.insert("Organization", { ... });
   * ```
   */
  advisoryLock(key: string): Promise<void>;
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/**
 * Progressive output to the calling client (SSE). Every fn stream is
 * RESUMABLE: the host buffers each chunk under a server-assigned
 * stream id (the `X-Pylon-Stream-Id` response header) with a
 * monotonically increasing sequence, so a client that loses its
 * connection reconnects to `GET /api/fn-streams/<id>` from its last
 * cursor and misses nothing — including the terminal result after the
 * handler already returned. The handler never blocks on (or notices)
 * client disconnects; it just keeps writing.
 */
export interface Stream {
  /**
   * The host-assigned resumable-stream id for THIS call, present when
   * the caller connected over SSE (`streamFn`). Persist it — e.g. on a
   * run row — and any device can attach to the live stream (or fetch
   * the buffered replay + final result) via `resumeStream(id)` /
   * `GET /api/fn-streams/<id>`. The id resumes to the outcome even when
   * the handler returns or throws before its first `write`. Absent for
   * non-streaming invocations (plain JSON calls, scheduled jobs).
   */
  readonly id?: string;

  /** Write a text chunk to the client (SSE). */
  write(data: string): void;

  /** Write a typed SSE event (`event: <name>` framing on the wire). */
  writeEvent(event: string, data: string): void;
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

export interface Scheduler {
  /** Schedule a function to run after a delay (milliseconds). */
  runAfter(
    delayMs: number,
    fnName: string,
    args: Record<string, unknown>
  ): Promise<string>;

  /** Schedule a function to run at a specific time (Unix ms). */
  runAt(
    timestamp: number,
    fnName: string,
    args: Record<string, unknown>
  ): Promise<string>;

  /**
   * Cancel a scheduled function that has not started. Pass the id
   * `runAfter` or `runAt` returned.
   *
   * Resolves `{ cancelled: true }` when the job will not run, and
   * `{ cancelled: false }` when the id is unknown or the job already
   * started or finished (a running job is not interrupted). Rejects with
   * `SCHEDULE_CANCEL_FAILED` when the cancel could not be saved; the job
   * then still runs.
   *
   * Inside a mutation, the cancel commits or rolls back with the
   * mutation: if the mutation throws, the job stays scheduled. From an
   * action, it takes effect at once.
   */
  cancel(scheduleId: string): Promise<{ cancelled: boolean }>;
}

/**
 * Transactional email transport.
 *
 * Sends through whatever provider the runtime is configured for
 * (PYLON_EMAIL_PROVIDER env var → SendGrid / Resend / Stack0 /
 * webhook). Available on action ctx only — sending email is external
 * I/O, not allowed in mutation transactions.
 *
 * This is the APP email channel (`PYLON_EMAIL_*`): arbitrary recipient
 * and body, so it must be the app's own provider. It is deliberately
 * separate from Pylon's built-in auth emails (codes / password reset /
 * invitations), which send via a `PYLON_AUTH_EMAIL_*` channel. On Pylon
 * Cloud the auth channel may be a shared, locked-down platform key, so
 * `ctx.email` stays inert until you set `PYLON_EMAIL_*` yourself — the
 * shared auth key can never be used to send arbitrary mail.
 *
 * The runtime owns provider config + credentials; functions only
 * supply the message. Failures are surfaced as thrown errors; on
 * success the return is void.
 *
 * Use cases: invite emails, password-reset hand-offs, notifications,
 * digest reports, calendar invites (attach an .ics with contentType
 * `text/calendar; method=REQUEST` and mail clients render an
 * RSVP-able event). NOT for marketing email — those should go
 * through a dedicated bulk transport, not the transactional path.
 */
export interface EmailAttachment {
  filename: string;
  /**
   * Full MIME content type, passed to the provider VERBATIM —
   * parameterized types like `text/calendar; method=REQUEST` are
   * preserved (that parameter is what makes an invite RSVP-able).
   */
  contentType: string;
  /** Base64-encoded file bytes. */
  content: string;
}

export interface EmailOptions {
  /** Single recipient address. */
  to: string;
  subject: string;
  /**
   * Plain-text body. Required even with `html` — it's the text/plain
   * part clients with HTML disabled fall back to.
   */
  text: string;
  /** Optional HTML body; providers send multipart with `text`. */
  html?: string;
  /**
   * Base64 attachments. Limits: at most 20 per email, 15MB of base64
   * text total (≈11MB of raw file data); larger sends throw before
   * any network I/O.
   */
  attachments?: EmailAttachment[];
}

export interface EmailSender {
  /** Send a plain-text email. `to` is a single address. */
  send(to: string, subject: string, body: string): Promise<void>;
  /** Send with options: HTML body and/or base64 attachments. */
  send(options: EmailOptions): Promise<void>;
}

// ---------------------------------------------------------------------------
// LLM — provider-abstracted text/tool-use completion
// ---------------------------------------------------------------------------

/**
 * Server-side LLM client. Available on every ctx variant (query,
 * mutation, action) because agent loops often run as queries —
 * read tool args from the message, ship the response back.
 *
 * The provider is chosen by the request's model: a provider declared
 * with `llm({ providers })` in app.ts that lists the model, else the
 * one configured from env (PYLON_LLM_PROVIDER + ANTHROPIC_API_KEY or
 * OPENAI_API_KEY). The wire shape is Anthropic Messages — OpenAI-
 * compatible providers translate at the transport boundary, so the
 * same caller code works against any of them.
 *
 * The framework does NOT expose this surface to the browser; clients
 * that need streaming should call POST /api/ai/stream directly.
 * `ctx.llm.complete` is server-only on purpose — the API key never
 * leaves the runtime process.
 */
export interface Llm {
  /**
   * Send a completion request to the configured LLM provider. The
   * shape is Anthropic Messages: a list of {role, content} pairs
   * where content is either a string or a list of content blocks
   * (text, tool_use, tool_result). Returns the full response once
   * the model finishes generating.
   *
   * For agent tool-use loops, inspect `response.stopReason` — when
   * it's `"tool_use"`, append the assistant's content (which
   * includes the `tool_use` blocks) plus your `tool_result`
   * follow-ups to the message list and call again. Loop until
   * `stopReason === "end_turn"`.
   *
   * Errors are thrown as standard Error objects with an `err.code`
   * property set to one of: `LLM_NOT_CONFIGURED`, `MODEL_NOT_ALLOWED`,
   * `MODEL_OVERRIDE_FORBIDDEN`, `PROVIDER_HTTP_<code>`,
   * `PROVIDER_UNREACHABLE`, `INVALID_REQUEST`.
   */
  complete(request: LlmCompleteRequest): Promise<LlmCompleteResponse>;

  /**
   * Streaming completion. `onEvent` fires for each event as the
   * provider emits it; the promise resolves with the same assembled
   * response `complete` returns, so a tool-use loop can inspect
   * `stop_reason` after the text has already been streamed out.
   *
   * The typical agent shape pumps deltas straight to the client:
   *
   * ```ts
   * const res = await ctx.llm.stream(
   *   { messages, tools },
   *   (e) => { if (e.type === "text_delta") ctx.stream.write(e.text); },
   * );
   * if (res.stop_reason === "tool_use") { ...run tools, loop... }
   * ```
   *
   * The function's call timeout (PYLON_FN_CALL_TIMEOUT, 30s default, or
   * the function's own `timeout`) is an idle timeout. A running stream
   * counts as activity, but no call outlives 10× its timeout, so a long
   * agent run should still declare its own `timeout`.
   *
   * Pass `{ signal }` to stop a stream early. When the signal aborts,
   * the promise rejects with `err.code === "LLM_CANCELLED"` and the
   * server closes the provider connection, so the model stops
   * generating (and billing) tokens. A stream still running when the
   * function returns or times out is cancelled the same way.
   *
   * Same errors and same gating as {@link Llm.complete} — including
   * the model allowlist, so streaming can't be used to reach a model
   * `complete` would refuse.
   */
  stream(
    request: LlmCompleteRequest,
    onEvent: (event: LlmStreamEvent) => void,
    options?: { signal?: AbortSignal },
  ): Promise<LlmCompleteResponse>;

  /**
   * Batch-embed texts via the configured embeddings provider. One
   * embedding per input, in input order. Pair with a
   * `field.vector(dims)` field and `ctx.db.vectorSearch` for
   * retrieval. From an action (which has no `ctx.db`), store via a
   * mutation:
   *
   * ```ts
   * const [vec] = await ctx.llm.embed([doc.body]);
   * await ctx.runMutation("saveEmbedding", { docId: doc.id, embedding: vec });
   * ```
   *
   * The embeddings provider is a separate axis from chat: with
   * `OPENAI_API_KEY` set it defaults to OpenAI
   * `text-embedding-3-small` (1536 dims) even when chat runs
   * Anthropic; `PYLON_EMBEDDINGS_PROVIDER=voyage` + `VOYAGE_API_KEY`
   * selects Voyage `voyage-3.5` (1024 dims).
   * `PYLON_EMBEDDINGS_MODEL` overrides the model.
   *
   * Not available in queries (reactive re-runs would re-bill the
   * provider) — embed in a mutation/action and store the vector.
   * Errors carry `err.code`: `EMBEDDINGS_NOT_CONFIGURED`,
   * `PROVIDER_HTTP_<code>`, `PROVIDER_UNREACHABLE`,
   * `INVALID_REQUEST`.
   */
  /**
   * Embeds text. The model is required unless
   * `PYLON_EMBEDDINGS_MODEL` is set; there is no built-in default,
   * because the embedding model fixes the vector space and swapping
   * it silently would leave a stored index unqueryable.
   */
  embed(input: string[], opts?: { model?: string }): Promise<number[][]>;
}

/**
 * One event from an in-flight {@link Llm.stream} call.
 *
 * `tool_use_start` opens a tool call; the `tool_input_delta` events
 * that follow carry its arguments as raw JSON fragments — concatenate
 * them and parse once, rather than parsing each fragment. `done`
 * always fires last, including on a partial failure.
 */
export type LlmStreamEvent =
  | { type: "text_delta"; text: string }
  /** Part of the reasoning summary, for a request with `thoughts: true`. */
  | { type: "thinking_delta"; thinking: string }
  | { type: "tool_use_start"; id: string; name: string }
  | { type: "tool_input_delta"; partial_json: string }
  | {
      type: "done";
      stop_reason: string;
      usage: LlmUsage;
    };

/**
 * Server-originated realtime push. Broadcasts an event to every
 * subscriber of a presence room — the same rooms clients join with
 * `useRoom(roomId, userId)`, and the same delivery path a member's
 * `broadcast()` uses.
 *
 * This is the surface for fanning agent output out to a second device
 * or a second tab that is CONNECTED RIGHT NOW: write tokens to the
 * room and every current watcher gets them, not just the caller
 * holding the HTTP response. Delivery is live-only — a subscriber that
 * reconnects does NOT replay messages sent during its gap. For output
 * that must survive a closed tab or a dropped connection, rely on the
 * fn stream itself: every `ctx.stream` stream is buffered server-side
 * and resumable by stream id (`streamFn`'s `onStreamId` +
 * `resumeStream` in the clients), including the final result after the
 * handler finished.
 *
 * Not available in queries — a reactive handler re-runs on every dep
 * change, which would re-broadcast each time.
 */
export interface Rooms {
  /**
   * Push `data` to every subscriber of `room` under `topic`.
   * Resolves `{ delivered: false }` when the room has no members —
   * broadcasting into an empty room is a no-op, not an error, so an
   * agent doesn't need to know whether anyone is watching.
   */
  broadcast(
    room: string,
    topic: string,
    data?: unknown,
  ): Promise<{ delivered: boolean }>;
}

/**
 * Durable workflows, driven from app code (`ctx.workflows` on mutations
 * and actions — not queries, whose reactive re-runs would re-start).
 * Workflows are declared in the app's `workflows/` directory; see the
 * `workflow()` export.
 */
export interface Workflows {
  /**
   * Start a workflow instance by name. Returns immediately with the
   * instance id — the engine's background driver executes the steps.
   *
   * With `key` (for example a lead id), at most one non-terminal run
   * exists per workflow name and key. If one exists, no new run starts
   * and its id is returned with `created: false`. A finished run frees
   * the key.
   */
  start(
    name: string,
    input?: unknown,
    opts?: { key?: string },
  ): Promise<{ id: string; created: boolean }>;
  /**
   * Send an event to a run. If the run is waiting for it
   * (`wf.waitForEvent(event)`), the run resumes and `delivered` is true.
   * Otherwise the event is buffered (`buffered: true`) and the run's next
   * `waitForEvent(event)` consumes it. Rejects when the run has finished
   * or already holds 100 buffered events. Events sent without data
   * arrive as `{}`.
   */
  sendEvent(
    workflowId: string,
    event: string,
    data?: unknown,
  ): Promise<{ delivered: boolean; buffered: boolean }>;
  /**
   * Cancel a run. No further step runs. A step already in progress may
   * finish, but its result is discarded. Resolves `cancelled: false` when
   * the run had already finished. Rejects for an unknown id.
   */
  cancel(
    workflowId: string,
    opts?: { reason?: string },
  ): Promise<{ cancelled: boolean }>;
  /** Read one run, or null if the id is unknown. */
  get(workflowId: string): Promise<WorkflowRunSummary | null>;
  /**
   * List runs, newest first. `status: "active"` matches every
   * non-terminal status. `limit` defaults to 100 (max 1000).
   *
   * ```ts
   * // Seller texted STOP: end every cadence for the lead.
   * const runs = await ctx.workflows.list({ key: leadId, status: "active" });
   * for (const run of runs) {
   *   await ctx.workflows.cancel(run.id, { reason: "STOP" });
   * }
   * ```
   */
  list(filter?: {
    name?: string;
    key?: string;
    status?: WorkflowRunStatus | "active";
    limit?: number;
  }): Promise<WorkflowRunSummary[]>;
}

/**
 * The application audit log (`ctx.audit` on mutations and actions).
 * Append-only, stored with the auth audit events.
 */
export interface AuditLog {
  /**
   * Record an event. The actor and tenant come from the caller's session.
   * `action` is a short dotted name (`lead.export`, `script.update`) and
   * is stored as `app.<action>`. `meta` values are stored as strings
   * (non-strings as JSON text); keep secrets out of it.
   *
   * Inside a mutation the event is written after the mutation commits and
   * dropped if it rolls back. Rejects with `AUDIT_WRITE_FAILED` when an
   * action's event could not be stored.
   */
  log(event: {
    action: string;
    entity?: string;
    entityId?: string;
    /** The user the event is about, when not the actor. */
    subject?: string;
    meta?: Record<string, unknown>;
  }): Promise<{ id: string }>;
}

/**
 * `ctx.apiKeys`: API keys for the app's own users, minted from server
 * code. For a service user the app runs (for example one per AI agent),
 * where the HTTP route `POST /api/auth/api-keys` does not fit because it
 * mints a key for the signed-in caller only.
 *
 * Actions only. The action must be `internal: true` or have called
 * `ctx.auth.elevate({ admin: true, reason })` after checking its own
 * caller; anything else is refused with `API_KEYS_FORBIDDEN`. Not in
 * mutations: a key is not part of the mutation's transaction.
 * Every call is in the server log with the function name and user id.
 */
export interface ApiKeys {
  /**
   * Mint a key for `userId`. The plaintext `key` is returned once and is
   * never readable again; store it where the key's holder can use it.
   * `expiresAt` is unix seconds. `name` is a label (at most 100
   * characters).
   */
  create(options: {
    userId: string;
    name?: string;
    expiresAt?: number;
  }): Promise<{ key: string; id: string; prefix: string; expiresAt: number | null }>;
  /**
   * Revoke key `keyId` of `userId`. `revoked` is false when no key of
   * that user has that id.
   */
  revoke(options: { userId: string; keyId: string }): Promise<{ revoked: boolean }>;
}

/**
 * `ctx.audit` on actions: {@link AuditLog.log} plus reads. Mutations get
 * only `log`: in a Postgres mutation the transaction holds a connection,
 * and a read would need a second.
 */
export interface Audit extends AuditLog {
  /**
   * Read events, newest first. A caller with a tenant reads that tenant's
   * events; a caller without one reads only events it performed. Admin
   * callers may pass `tenant` or read all tenants. `action` matches
   * `lead.export` as `app.lead.export`; framework actions
   * (`entity.update`, `retention.delete`) and auth action names match as
   * given. `limit` defaults to 100 (max 1000). To page,
   * pass `beforeId` set to the last event's `id`. `before` (unix seconds)
   * limits by time.
   */
  list(filter?: {
    entity?: string;
    entityId?: string;
    actor?: string;
    action?: string;
    tenant?: string;
    before?: number;
    beforeId?: string;
    limit?: number;
  }): Promise<AuditEntry[]>;
}

export interface AuditEntry {
  id: string;
  /** Unix seconds. */
  createdAt: number;
  /** `app.<action>`, `entity.insert|update|delete`, `retention.delete`, or an auth action. */
  action: string;
  actor: string | null;
  subject: string | null;
  tenant: string | null;
  entity: string | null;
  entityId: string | null;
  ip: string | null;
  success: boolean;
  reason: string | null;
  /** For `entity.*` events, `fields` lists the changed field names. */
  meta: Record<string, string>;
}

export type WorkflowRunStatus =
  | "pending"
  | "running"
  | "sleeping"
  | "waiting"
  | "completed"
  | "failed"
  | "cancelled";

/** A workflow run without its step history. Times are unix seconds. */
export interface WorkflowRunSummary {
  id: string;
  name: string;
  key: string | null;
  status: WorkflowRunStatus;
  input: unknown;
  output: unknown;
  error: string | null;
  cancelReason: string | null;
  /** Event name the run is waiting for, when `status` is "waiting". */
  waitingFor: string | null;
  /** When the current wait times out, if it has a timeout. */
  waitDeadline: number | null;
  /** When the current sleep ends. */
  wakeAt: number | null;
  /** Events sent but not yet consumed by a `waitForEvent`. */
  bufferedEvents: number;
  createdAt: number | null;
  startedAt: number | null;
  completedAt: number | null;
}

export interface LlmMessage {
  role: "user" | "assistant" | "system" | "tool";
  content: string | LlmContentBlock[];
}

/**
 * A prompt-cache breakpoint (Anthropic). Five minutes is the default TTL;
 * a cache write costs 1.25x base input for "5m" and 2x for "1h", and a
 * cache read costs about 0.1x. OpenAI caches long prompts by itself and
 * ignores this.
 */
export interface LlmCacheControl {
  type: "ephemeral";
  ttl?: "5m" | "1h";
}

export type LlmContentBlock =
  /**
   * `cache_control` caches the prompt up to and including this block, so
   * later calls that start with the same blocks read it from the cache.
   */
  | { type: "text"; text: string; cache_control?: LlmCacheControl }
  | {
      type: "tool_use";
      id: string;
      name: string;
      input: Record<string, unknown>;
      /**
       * Provider data for the call, from an OpenAI-protocol reply. Send
       * the block back unchanged: Gemini keeps its thought signature here
       * and refuses a follow-up request without it.
       */
      extra_content?: unknown;
    }
  | {
      type: "tool_result";
      tool_use_id: string;
      content: string;
      is_error?: boolean;
    }
  /** An image the model reads: png, jpeg, gif or webp, as base64. */
  | { type: "image"; source: LlmMediaSource }
  /**
   * A document the model reads: a PDF or plain text, as base64. Anthropic
   * only: the OpenAI provider refuses it (LLM_UNSUPPORTED_CONTENT).
   */
  | { type: "document"; source: LlmMediaSource; title?: string }
  /**
   * The model's summary of its reasoning, in a reply to a request with
   * `thoughts: true`. It comes before the reply's text and tool calls. It
   * can go back in a follow-up request; no provider gets it.
   */
  | { type: "thinking"; thinking: string };

/** The bytes of an image or document block. */
export interface LlmMediaSource {
  type: "base64";
  media_type: string;
  data: string;
}

export interface LlmTool {
  name: string;
  description?: string;
  /** JSON Schema object describing the tool's input shape. */
  input_schema: Record<string, unknown>;
}

export interface LlmCompleteRequest {
  /**
   * The model to run. Required unless the app declares one in the
   * manifest with `llm({ defaultModel })`. There is no built-in
   * fallback: a hardcoded model name goes stale as soon as the
   * provider ships a new generation. Subject to
   * `PYLON_AI_MODELS_ALLOWED` gating for non-admin callers.
   */
  model?: string;
  messages: LlmMessage[];
  system?: string;
  tools?: LlmTool[];
  /** Defaults to 4096. */
  max_tokens?: number;
  temperature?: number;
  /**
   * Automatic prompt caching: the provider puts the breakpoint on the last
   * cacheable block and moves it forward as a conversation grows. Use it
   * for tool loops and chats. For a breakpoint at a fixed place (a shared
   * prefix followed by text that changes on each call), set
   * `cache_control` on a text block instead.
   */
  cache_control?: LlmCacheControl;
  /**
   * Which tool the model must call: "auto" (the model decides, the
   * default), "any" (some tool), "tool" (the named tool), or "none".
   * Forcing a tool is the dependable way to get structured output.
   */
  tool_choice?: LlmToolChoice;
  /**
   * Asks the model for a summary of its reasoning. It arrives as
   * `thinking` blocks, and as `thinking_delta` events in a stream. Only
   * Gemini through the OpenAI protocol sends one; other providers refuse
   * the request with LLM_UNSUPPORTED.
   */
  thoughts?: boolean;
}

export type LlmToolChoice =
  | { type: "auto" }
  | { type: "any" }
  | { type: "tool"; name: string }
  | { type: "none" };

export interface LlmUsage {
  /**
   * Input tokens at the full price: the tokens after the last cache
   * breakpoint. The whole prompt is input_tokens +
   * cache_creation_input_tokens + cache_read_input_tokens.
   */
  input_tokens: number;
  output_tokens: number;
  /**
   * Tokens written to the prompt cache. 0 on OpenAI. Absent when the app
   * runs on a Pylon runtime before 0.22.66.
   */
  cache_creation_input_tokens?: number;
  /** Tokens read from the prompt cache. Absent before Pylon 0.22.66. */
  cache_read_input_tokens?: number;
}

export interface LlmCompleteResponse {
  model: string;
  content: LlmContentBlock[];
  /** `end_turn` | `tool_use` | `max_tokens` | `stop_sequence` */
  stop_reason: string;
  usage: LlmUsage;
}

// ---------------------------------------------------------------------------
// Connections — per-user OAuth integrations
// ---------------------------------------------------------------------------

/**
 * Server-side connection registry. Apps declare connections via
 * `defineConnection({...})` in `app.ts`; this surface fetches fresh
 * access tokens (auto-refresh), starts OAuth flows, and stores API keys.
 *
 * Available on mutation + action ctx only — connections perform
 * external I/O (token refresh, DB writes) that doesn't belong
 * inside a reactive query.
 *
 * Who may do what:
 * - `owner: "user"` (default): the signed-in caller's own connection.
 *   Every op needs a signed-in, non-guest caller.
 * - `owner: "app"`: one connection for the whole app. `get` works for
 *   any caller, including an anonymous visitor's request, so the
 *   function decides what the caller may do with it. `authorizeUrl`,
 *   `setCredentials`, and `disconnect` need an admin
 *   (`ctx.auth.elevate({ admin: true, reason })`).
 */
export interface Connections {
  /**
   * Mint the URL the browser should navigate to so the account can be
   * linked. `name` matches an OAuth `defineConnection({...})` entry.
   * `postRedirect` (optional, a relative path) is where the browser
   * lands after a successful callback — defaults to `/`.
   *
   * Throws `CONNECTIONS_NOT_CONFIGURED`, `CONNECTION_UNKNOWN`,
   * `CONNECTION_FORBIDDEN`, `CONNECTION_WRONG_KIND`,
   * `CONNECTION_MANAGED` (the hosting platform runs this app
   * connection's flow), `PROVIDER_NOT_CONFIGURED`, or
   * `ENCRYPTION_REQUIRED` (tokens are not allowed to land in plaintext).
   */
  authorizeUrl(
    name: string,
    opts?: { postRedirect?: string }
  ): Promise<{ url: string }>;

  /**
   * Returns a fresh access token. If the stored token expires within
   * 60s, the framework refreshes it first (through the hosting
   * platform for a brokered app connection), persists the new pair,
   * then returns it. For an API-key connection `accessToken` is the
   * first key field and `credentials` holds every field.
   *
   * `accountId` is the provider's id for the connected account
   * (Square merchant, Stripe account, Clover merchant). `metadata`
   * holds non-secret provider data (Mailchimp's `dc`).
   *
   * Throws `CONNECTION_NOT_LINKED` when nothing is connected yet,
   * `REFRESH_FAILED` when the provider rejects the refresh token (the
   * account must be linked again).
   */
  get(name: string): Promise<{
    accessToken: string;
    scope: string | null;
    expiresAt: number | null;
    accountId: string | null;
    metadata: Record<string, unknown> | null;
    credentials: Record<string, string> | null;
  }>;

  /** The linked connections the caller can see: their own and the
   *  app's. Token values are NOT included — call `get(name)`. */
  list(): Promise<{
    connections: Array<{
      name: string;
      provider: string;
      owner: "user" | "app";
      kind: "oauth" | "api_key";
      accountId: string | null;
      scope: string | null;
      expiresAt: number | null;
      updatedAt: number;
    }>;
  }>;

  /**
   * Store an API-key connection. `credentials` must have exactly the
   * connection's fields. For a known provider (`stripe`, `square`,
   * `toast`) the provider is called first to confirm the key works.
   *
   * Throws `CONNECTION_WRONG_KIND`, `INVALID_CREDENTIALS`, or
   * `CREDENTIAL_CHECK_FAILED`.
   */
  setCredentials(
    name: string,
    credentials: Record<string, string>
  ): Promise<{ connected: boolean; accountId: string | null }>;

  /** Remove the stored connection. Provider-side revocation is
   *  the caller's responsibility — most providers expose a separate
   *  `/revoke` endpoint that this surface intentionally doesn't
   *  call (revoke vs unlink semantics differ per provider). */
  disconnect(name: string): Promise<{ disconnected: boolean }>;
}

// ---------------------------------------------------------------------------
// Context objects — what handlers receive
// ---------------------------------------------------------------------------

/** Options for `ctx.requireMember()`. */
export interface RequireMemberOptions {
  /**
   * Allowed role(s). The caller's membership role must be one of these.
   * Omit to require ANY membership regardless of role.
   */
  role?: string | string[];
  /**
   * The membership entity to check. Default `"OrgMember"` — the same entity
   * the framework's org/tenant machinery uses. Override for a custom model.
   */
  entity?: string;
  /** Field on the membership entity holding the org/tenant id. Default `"orgId"`. */
  orgField?: string;
  /** Field holding the user id. Default `"userId"`. */
  userField?: string;
  /** Field holding the role. Default `"role"`. */
  roleField?: string;
}

/** The membership row returned by `ctx.requireMember()`. */
export type MemberRow = Record<string, unknown> & { role?: string };

/**
 * Assert the caller is a member of `orgId` (optionally with one of `role`),
 * returning the membership row. Throws a typed error otherwise:
 * `UNAUTHENTICATED` (no signed-in user), `MISSING_ORG` (no orgId), or
 * `FORBIDDEN` (not a member / wrong role).
 *
 * This is the authoritative authorization gate for org-scoped writes —
 * actions + mutations BYPASS entity read policies, so a function that trusts
 * an attacker-supplied `orgId`/`projectId` is an IDOR unless it re-checks
 * membership. `requireMember` makes the safe path the default path.
 *
 * ```ts
 * export default mutation({
 *   args: { orgId: v.id("Organization"), name: v.string() },
 *   async handler(ctx, args) {
 *     await ctx.requireMember(args.orgId, { role: ["owner", "admin"] });
 *     // …safe to mutate org-scoped data now…
 *   },
 * });
 * ```
 *
 * The membership entity must let the caller read their OWN membership row
 * (the standard `auth.userId == data.userId` read policy) — the check runs
 * with the caller's identity.
 */
export type RequireMember = (
  orgId: string,
  opts?: RequireMemberOptions,
) => Promise<MemberRow>;

/**
 * Signed file-download URLs. `GET /api/files/<id>` only serves a file to its
 * owner (or an unscoped admin) — `signedUrl` is the supported way to
 * authorize a cross-user read: the host mints a short-lived HMAC-signed
 * path (`/api/files/<id>?sig=...&exp=...`) that the GET handler honors as
 * an alternative to the owner check, anonymously fetchable (works in
 * `<img src>` and download links).
 *
 * WHO gets a URL is the calling function's responsibility — wrap the mint
 * in a function that checks membership and the file association.
 * The application must validate file ownership before it sets Event.fileId.
 * Clients must not be able to set that field to an arbitrary private file:
 *
 * ```ts
 * export default query({
 *   args: { eventId: v.id("Event"), fileId: v.string() },
 *   async handler(ctx, args) {
 *     const event = await ctx.db.get("Event", args.eventId);
 *     if (!event || event.fileId !== args.fileId) {
 *       throw ctx.error("NOT_FOUND", "Event file not found.");
 *     }
 *     await ctx.requireMember(event.orgId, { role: "organizer" });
 *     return { url: await ctx.files.signedUrl(args.fileId) };
 *   },
 * });
 * ```
 */
/**
 * `ctx.crdt` (actions only): read and change a row's live CRDT document, the
 * one editors bind to with `@pylonsync/loro`. Bytes are Loro's own formats.
 * `@pylonsync/loro/server` wraps this in a `LoroDoc` (`openLiveDoc`).
 *
 * Each `apply` is its own write: it merges, then reaches everyone editing at
 * once, so it cannot roll back with a mutation (queries and mutations get
 * CRDT_ACTIONS_ONLY). Policies follow the `ctx.db` rule: they apply under
 * strict function policies (`PYLON_STRICT_FN_POLICIES=1`), except through
 * `ctx.crdt.unsafe`. Without strict policies, check access yourself.
 */
export interface Crdt {
  /** The row's whole document, or null when the row does not exist (or, under
   *  strict policies, the caller may not read it). */
  snapshot(entity: string, id: string): Promise<Uint8Array | null>;
  /** The changes since `version` (a Loro version vector, `doc.oplogVersion().encode()`),
   *  or null as for {@link Crdt.snapshot}. */
  since(entity: string, id: string, version: Uint8Array): Promise<Uint8Array | null>;
  /** Merge a Loro update into the row and broadcast it. */
  apply(entity: string, id: string, update: Uint8Array): Promise<void>;
  /** The same operations with server trust even under strict policies. */
  unsafe: Omit<Crdt, "unsafe">;
}

export interface Files {
  /**
   * Mint a signed download path for a file id. `ttlSecs` is a whole number
   * of seconds: it defaults to 300 and is capped at 24h. A signed URL is a
   * bearer capability, so keep lifetimes short.
   */
  signedUrl(fileId: string, opts?: { ttlSecs?: number }): Promise<string>;
  /**
   * What the host knows of a stored file, in any function. On a backend
   * that tracks owners (local disk, Stack0, a private S3 bucket) `ownerId`
   * is who uploaded or stored it, and a file that does not exist is null.
   * A backend that does not (`ownerTracked: false`, a public S3 bucket)
   * knows no owner: there a file id is a capability, so check who may use
   * it yourself, for example by recording uploads in your own rows.
   */
  info(fileId: string): Promise<FileInfo | null>;
}

/** {@link Files.info}. */
export interface FileInfo {
  id: string;
  /** Recorded at upload, when the backend keeps it. */
  contentType: string | null;
  /** The uploader, or null when the backend does not track it or the system stored it. */
  ownerId: string | null;
  public: boolean;
  /** The backend records owners, so `ownerId` and a null answer can be trusted. */
  ownerTracked: boolean;
}

/** {@link ActionFiles.read}. */
export interface ReadFile {
  id: string;
  contentType: string | null;
  size: number;
  data: Uint8Array;
}

/** Options for {@link ActionFiles.store}. */
export interface StoreFileOptions {
  /** File name, 1-255 characters, no path separators. */
  name: string;
  /** Defaults to `application/octet-stream`. */
  contentType?: string;
  /** Readable by anyone, signed in or not. Defaults to false. */
  public?: boolean;
}

/** A file written by {@link ActionFiles.store}. */
export interface StoredFile {
  id: string;
  /** Where the file is served: `/api/files/<id>` or the storage CDN URL. */
  url: string;
  size: number;
}

/**
 * `ctx.files` in an action: the read-side {@link Files} plus writes to the
 * app's file storage (the backend `/api/files` uses). Writes run only in
 * actions: a stored or deleted file cannot roll back with a query or
 * mutation.
 *
 * A stored file is owned by the calling user and tenant, as if that user
 * had uploaded it. With no user (a cron, a public webhook) the file is
 * system-owned: readable through {@link Files.signedUrl} or
 * {@link ActionFiles.externalUrl}, by an unscoped admin, or by anyone when
 * `public` is set. The `url` of a private system-owned file opens for
 * nobody else, so hand out a signed URL instead.
 */
export interface ActionFiles extends Files {
  /**
   * Store bytes as a new file. At most 25 MiB, or `PYLON_MAX_UPLOAD_BYTES`
   * when that is lower.
   */
  store(
    data: Uint8Array | ArrayBuffer | string,
    opts: StoreFileOptions,
  ): Promise<StoredFile>;
  /**
   * Fetch a URL on the host and store the response as a new file, for
   * results a provider serves from its own URL (a generated video). The
   * bytes go from the source to storage and never through the function, so
   * the limit is the upload limit (200 MiB, or `PYLON_MAX_UPLOAD_BYTES`).
   *
   * Only `http` and `https`. The host refuses addresses on its own network
   * (loopback, private, link-local), also after a redirect. `contentType`
   * defaults to the response's. The download must end within the action's
   * `timeout`, or the call throws `FETCH_TIMEOUT`: give the action a
   * `timeout` that covers a large file.
   */
  storeFromUrl(url: string, opts: StoreFileOptions): Promise<StoredFile>;
  /** Delete a stored file. `deleted` is false when it did not exist. */
  delete(fileId: string): Promise<{ deleted: boolean }>;
  /**
   * A URL that a service outside the app can fetch the file from, with no
   * session: the CDN URL of a public file, or a presigned URL for a private
   * one. Use it to hand a file to a provider (an image-to-video model). It
   * is a bearer capability: give it only to the service that needs it.
   *
   * `ttlSecs` is a whole number of seconds: it defaults to 3600 and is
   * capped at 7 days. Stack0 issues private URLs for at least an hour. Local
   * disk has no such URL and throws `NO_EXTERNAL_URL`.
   *
   * On local disk and Stack0 a file that does not exist throws `NOT_FOUND`.
   * S3 makes the URL without asking the bucket, so for a missing object it
   * returns a URL, and the service that fetches it gets the error.
   */
  externalUrl(fileId: string, opts?: { ttlSecs?: number }): Promise<string>;
  /**
   * A stored file's bytes, with server trust: the function decides who may
   * read it. At most the host's upload limit (25 MiB, or
   * `PYLON_MAX_UPLOAD_BYTES`).
   */
  read(fileId: string): Promise<ReadFile>;
}

/** What `fetch` on a {@link ServiceInstance} takes. */
export interface ServiceFetchInit {
  /** Default: `GET`. */
  method?: string;
  headers?: HeadersInit;
  /** Sent whole; at most 16 MB. */
  body?: BodyInit | null;
  /** Aborting it stops the request and rejects the promise or the body. */
  signal?: AbortSignal;
}

/** The machine of one row, from `ctx.services.instance(name, key)`. */
export interface ServiceInstance {
  readonly name: string;
  readonly key: string;
  /**
   * Send an HTTP request to the instance. `path` starts with `/`. The host
   * makes the request and adds `Authorization: Bearer <the instance's
   * token>`; the token is never in the function's process. The response
   * body streams. A sleeping instance wakes on the request.
   */
  fetch(path: string, init?: ServiceFetchInit): Promise<Response>;
  /**
   * GET `path` from the instance and store the response body in the app's
   * file storage, as {@link ActionFiles.store} does. The host downloads
   * the body, so it never passes through the function: the limit is the
   * server's upload limit (`PYLON_MAX_UPLOAD_BYTES`), not 16 MB. The file
   * is owned by the calling user; with no user it is system-owned, as
   * {@link ActionFiles} describes. `contentType` defaults to the response's
   * type. Throws with `code` `SERVICE_REQUEST_FAILED` (a status that is
   * not 2xx, or no answer), `FILE_TOO_LARGE` or `INVALID_FILE_NAME`. When
   * the call is cancelled, the download stops and nothing is stored.
   */
  store(path: string, opts: StoreFileOptions): Promise<StoredFile>;
}

/**
 * `ctx.services` — the machines of a service declared with `per` in
 * app.ts (`service({ name: "editor", per: "Film", maxInstances: 500, ... })`).
 * Each key has its own machine, disk and token. Actions only.
 *
 * ```ts
 * export default action({
 *   args: { filmId: v.id("Film") },
 *   async handler(ctx, { filmId }) {
 *     const editor = await ctx.services.instance("editor", filmId);
 *     const res = await editor.fetch("/render", { method: "POST" });
 *     return res.json();
 *   },
 * });
 * ```
 */
export interface Services {
  /**
   * The instance for `key`: 1 to 64 letters, digits, `_` or `-`; use the
   * row's id. The first call for a key makes the machine and waits until
   * it answers its health path (up to 2 minutes). Later calls return at
   * once. Throws with `code` `SERVICE_INSTANCE_LIMIT`,
   * `SERVICE_INSTANCE_ORG_LIMIT`, `SERVICE_INSTANCE_RATE_LIMIT`,
   * `SERVICE_INSTANCE_FAILED`, `SERVICE_INSTANCE_TIMEOUT`, `INVALID_KEY` or
   * `SERVICE_NOT_FOUND`.
   */
  instance(name: string, key: string): Promise<ServiceInstance>;
  /**
   * Delete the machine for `key` and its files. Returns false when there
   * was none; safe to call twice. The host also does this when a row of
   * the service's `per` entity is deleted.
   */
  destroy(name: string, key: string): Promise<boolean>;
}

/**
 * Shard tickets: short-lived, signed permission to join one realtime shard,
 * with claims the shard's authorization hooks read without a database
 * call. Check what the user may do here, then mint:
 *
 * ```ts
 * export default mutation({
 *   args: { characterId: v.id("Character") },
 *   async handler(ctx, args) {
 *     const c = await ctx.db.get("Character", args.characterId);
 *     if (c?.ownerId !== ctx.auth.userId) throw ctx.error("FORBIDDEN", "not your character");
 *     const shard = `zone-${c.zone}`;
 *     const ticket = await ctx.shards.ticket(shard, {
 *       subscriberId: c.id,
 *       claims: { character: c.id, realm: c.realm },
 *     });
 *     return { shard, ticket };
 *   },
 * });
 * ```
 *
 * The client passes the ticket when it connects (`connectShard(shard, {
 * ticket })`). The shard rejects a ticket for another shard, another
 * subscriber id, or past its expiry.
 */
export interface Shards {
  /**
   * Mint a ticket for `shardId`. `subscriberId` defaults to the calling
   * user's id; `ttlSecs` defaults to 60 and is capped at 3600 by the host.
   */
  ticket(
    shardId: string,
    opts?: { subscriberId?: string; claims?: Record<string, unknown>; ttlSecs?: number },
  ): Promise<string>;

  /**
   * Start shard `shardId` of a kind declared with `shard({...})` in app.ts.
   * `params` reach the module's `init`. Actions only: a mutation's
   * rollback cannot undo it.
   *
   * On an app that runs on several machines, the shard runs on the one
   * with the most free capacity, or on `opts.machine` (a machine id, as
   * `ShardInfo.machine` reports it). `maxInstances` counts every machine.
   *
   * Throws `SHARD_EXISTS` when the id is running, `SHARD_LIMIT_REACHED`
   * at the kind's `maxInstances`, `SHARD_KIND_NOT_FOUND`,
   * `SHARD_ID_INVALID`, `SHARD_INIT_FAILED` when `init` refuses, or
   * `SHARD_MACHINE_UNAVAILABLE` when `opts.machine` is not running.
   */
  create(
    kind: string,
    shardId: string,
    params?: unknown,
    opts?: { machine?: string },
  ): Promise<ShardInfo>;

  /** Stop a shard and close its subscribers' connections. Resolves to
   *  `false` when no shard has that id. Actions only. */
  stop(shardId: string): Promise<boolean>;

  /** A running shard, or `null`. */
  get(shardId: string): Promise<ShardInfo | null>;

  /** Every running shard. */
  list(): Promise<ShardInfo[]>;

  /**
   * Move a player from shard `from` to shard `to` (a zone line, a dungeon,
   * a match), possibly on another machine. The source module's
   * `transfer_out` removes the player's entity and the target's
   * `transfer_in` adds it, with its state. The player's connections get a
   * transfer frame with a ticket for `to` (for the same user, with
   * `opts.claims`), and the client libraries reconnect there. The target's
   * `transfer_in` sees that ticket to decide. Actions only.
   *
   * On an error the player stays in `from`. Throws
   * `SHARD_TRANSFER_REFUSED` when a module refuses,
   * `SHARD_TRANSFER_NO_PLAYER` when `from` has no entity for the
   * subscriber, `SHARD_TRANSFER_BUSY` while it is already moving,
   * `SHARD_TRANSFER_UNSUPPORTED`, or `SHARD_NOT_FOUND`.
   */
  transfer(
    from: string,
    subscriberId: string,
    to: string,
    opts?: { claims?: Record<string, unknown> },
  ): Promise<ShardTransfer>;

  /**
   * Send a message to shards on any machine: `"shard:<id>"` for one,
   * `"group:<name>"` for the shards whose module lists that group, `"all"`
   * for every shard. The module's `on_message` gets `topic` and `data` as
   * JSON bytes at the start of its next tick, with an empty sender. For a
   * GM command, a realm-wide event, or a server-side alert. Actions only.
   *
   * Delivery is at most once: a shard that is stopped, busy (1024 messages
   * waiting), or on a machine that cannot be reached, misses it. Throws
   * `SHARD_MESSAGE_INVALID` for a bad target, an empty topic (at most 128
   * bytes), or data over 64 KB.
   */
  publish(to: string, topic: string, data?: unknown): Promise<void>;

  /**
   * Send `input` to shard `shardId`, on any machine. The module's
   * `apply_input` gets it on the shard's next tick, from the empty
   * subscriber id (no connection can have it), in the shard's input
   * format. For a GM command, or a keep claimed on the website.
   *
   * In a mutation the input is sent after the mutation commits, and not
   * at all when it rolls back. Delivery is at most once: a shard that
   * stops, a full input queue, or a machine that cannot be reached loses
   * it. In an action, a shard on this machine has it when this resolves.
   * Throws `SHARD_INPUT_INVALID` for a bad id or an input over 64 KB of
   * JSON, and in an action `SHARD_NOT_FOUND` or `SHARD_BUSY`.
   */
  send(shardId: string, input: unknown): Promise<void>;
}

/** A finished `ctx.shards.transfer`. */
export interface ShardTransfer {
  /** The shard the player is in now. */
  shard: string;
  /** A ticket for it, which the transfer frame also carried. */
  ticket: string;
}

/** `ctx.shards` in a query: tickets and reads, no start or stop. */
export type ShardsReader = Pick<Shards, "ticket" | "get" | "list">;

/** `ctx.shards` in a mutation: a query's, and inputs sent after the commit. */
export type ShardsWriter = Pick<Shards, "ticket" | "get" | "list" | "send">;

/** A running shard, from `ctx.shards.create`, `get`, or `list`. */
export interface ShardInfo {
  id: string;
  /** The shard kind's name. */
  kind: string;
  /** Ticks run so far. */
  tick: number;
  subscribers: number;
  /** False once the shard stopped (finished, idle, or failed) and before
   *  the host removes it. */
  running: boolean;
  /** Why the module stopped, when it trapped. */
  error?: string;
  /** The machine that runs it, when the app runs on several. */
  machine?: string;
}

/** Context for query handlers (read-only).
 *
 * NOTE: `ctx.llm` is NOT exposed here. Queries are reactive: a
 * subscribed query re-runs whenever its `ctx.db.*` reads change.
 * Calling a stochastic, paid LLM from a query would (a) silently
 * burn the framework's API key on every dep invalidation, and
 * (b) violate the reactive purity contract (same inputs → same
 * outputs). LLM calls belong in mutations (transactional) or
 * actions (external I/O). */
export interface QueryCtx<R extends AuthRequirement = "optional"> {
  db: DbReader;
  auth: AuthInfo<R>;
  /** Environment variables / secrets. */
  env: Record<string, string>;
  /**
   * Create a typed error. Unlike the mutation version there's no
   * transaction to roll back — this exists so a query can answer with a
   * code the caller can branch on (`AUCTION_NOT_FOUND`) instead of a bare
   * `throw new Error(...)`, which reaches the client as `UNKNOWN`.
   */
  error(code: string, message: string): Error;
  /** Assert org membership (optionally a role) — see {@link RequireMember}. */
  requireMember: RequireMember;
  /** Signed file-download URLs — see {@link Files}. */
  files: Files;
  /** Shard tickets and reads — see {@link Shards}. */
  shards: ShardsReader;
  /**
   * Fires when the host cancels this call (idle timeout exceeded).
   * Thread it into `fetch(url, { signal: ctx.signal })` or SDK calls so
   * a cancelled call stops its outbound work too — the runtime already
   * makes every later `ctx.*` call throw `CALL_CANCELLED`. Optional
   * because older hosts don't send cancel frames.
   */
  signal?: AbortSignal;
}

/** Context for mutation handlers (read + write, transactional). */
export interface MutationCtx<R extends AuthRequirement = "optional"> {
  db: DbWriter;
  auth: AuthInfo<R>;
  stream: Stream;
  scheduler: Scheduler;
  /** Environment variables / secrets. */
  env: Record<string, string>;
  /** Provider-abstracted LLM client. */
  llm: Llm;
  /** Server-originated realtime push — see {@link Rooms}. */
  rooms: Rooms;
  /** Per-user OAuth connection registry. */
  connections: Connections;
  /** Durable workflows: start / deliver events — see {@link Workflows}. */
  workflows: Workflows;
  /** Application audit log (write only in mutations) — see {@link AuditLog}. */
  audit: AuditLog;
  /** Signed file-download URLs — see {@link Files}. */
  files: Files;
  /** Shard tickets, reads, and inputs after the commit — see {@link Shards}. */
  shards: ShardsWriter;
  /** Create a typed error that triggers rollback. */
  error(code: string, message: string): Error;
  /** Assert org membership (optionally a role) — see {@link RequireMember}. */
  requireMember: RequireMember;
  /**
   * Fires when the host cancels this call (idle timeout exceeded).
   * Thread it into `fetch(url, { signal: ctx.signal })` or SDK calls so
   * a cancelled call stops its outbound work too — the runtime already
   * makes every later `ctx.*` call throw `CALL_CANCELLED`. Optional
   * because older hosts don't send cancel frames.
   */
  signal?: AbortSignal;
}

/** Context for action handlers (external I/O, non-transactional). */
/** One DNS record a tenant must set (name + value), as returned by the
 *  registrar/CDN. Used for the CNAME target's DCV + ownership TXT records. */
export interface TenantDomainDns {
  name: string;
  value: string;
}

/** The result of attaching / polling a tenant (platform) custom domain —
 *  everything your app shows its end-customer to complete DNS setup. */
export interface TenantDomainResult {
  hostname: string;
  /** "provisioning" until the cert is active, then "ready". */
  status: string;
  /** Whether the hostname + TLS certificate are both active. */
  active?: boolean;
  /**
   * True for an apex domain (`acme.com`). An apex cannot be a CNAME, so the
   * customer adds A/AAAA records pointing at the app instead.
   */
  apex?: boolean;
  /**
   * Every DNS record the customer adds, for both kinds of domain: a CNAME
   * (subdomain) or A/AAAA (apex), plus ownership and certificate records.
   */
  records?: TenantDomainRecord[];
  /** The CNAME the customer points a subdomain at; null for an apex. */
  cnameTarget: string | null;
  /** TXT record proving domain ownership before DNS cutover (or null). */
  ownership: TenantDomainDns | null;
  /** TXT records that issue the DV certificate. */
  dcv: TenantDomainDns[];
  /** Human-readable provisioning errors, empty when healthy. */
  errors: string[];
}

export interface TenantDomainRecord {
  type: "A" | "AAAA" | "CNAME" | "TXT";
  name: string;
  value: string;
  /** What the record is for, to show the customer. */
  purpose: string;
}

/**
 * Platform domains: attach / register / detach custom domains for your app's
 * OWN end-customers, so each tenant can reach your app on their own hostname.
 *
 * Cloud-only — proxies to the Pylon Cloud control plane (which holds the
 * Cloudflare/registrar credentials the app never sees). On a self-hosted Pylon
 * every method throws a typed `DOMAINS_NOT_CONFIGURED` error.
 *
 * A newly attached hostname is trusted by the app's CORS / WebSocket / SSR
 * gates automatically (the runtime refreshes the trusted-host set from the
 * control plane) — no redeploy per tenant.
 *
 * @example
 * ```ts
 * // In an action, when your customer adds their domain:
 * const d = await ctx.domains.add("app.customer.com");
 * // Show them: CNAME app.customer.com -> d.cnameTarget, plus d.dcv TXT records.
 * // Later, poll:
 * const s = await ctx.domains.status("app.customer.com"); // s.active === true
 * ```
 */
/** One domain-availability / pricing result from a search. */
export interface DomainAvailability {
  domainName: string;
  sld: string;
  tld: string;
  purchasable: boolean;
  premium?: boolean;
  /** First-term price (USD), when purchasable. */
  purchasePrice?: number;
  renewalPrice?: number;
  purchaseType?: string;
  /** Why it isn't purchasable, when unavailable. */
  reason?: string | null;
}

/** A registrant/admin/tech/billing contact for a domain registration. */
export interface DomainContact {
  firstName: string;
  lastName: string;
  companyName?: string;
  address1: string;
  address2?: string;
  city: string;
  state: string;
  zip: string;
  country: string;
  email: string;
  phone: string;
  fax?: string;
}

/** Options for {@link Domains.register}. `purchasePrice` is the most you will
 *  pay, in dollars: the registration is refused when the price is higher.
 *  With no `contacts.registrant`, the platform's contact is the registrant;
 *  the other contacts are not used. One year is bought (`years` must be 1 or
 *  unset) and the domain renews each year unless `autorenewEnabled` is false.
 *  The platform holds the domain's DNS, so `nameservers` is refused.
 *  `privacyEnabled` and `promoCode` are accepted and not used. */
export interface RegisterDomainOptions {
  years?: number;
  autorenewEnabled?: boolean;
  privacyEnabled?: boolean;
  nameservers?: string[];
  contacts?: {
    registrant: DomainContact;
    admin?: DomainContact;
    tech?: DomainContact;
    billing?: DomainContact;
  };
  purchasePrice?: number;
  promoCode?: string;
}

/** Result of a domain registration. */
export interface RegisteredDomainResult {
  domain: {
    domainName: string;
    createDate?: string;
    expireDate?: string;
    autorenewEnabled?: boolean;
    locked?: boolean;
    privacyEnabled?: boolean;
    nameservers?: string[];
    renewalPrice?: number;
  };
  order?: number;
  totalPaid?: number;
}

export interface Domains {
  /** Attach a custom domain for one of your end-customers. Returns the DNS the
   *  customer must set (the CNAME target + ownership/DCV TXT records). */
  add(hostname: string): Promise<TenantDomainResult>;
  /** Poll a tenant domain's verification + certificate status. */
  status(hostname: string): Promise<TenantDomainResult>;
  /** Detach a tenant domain (deletes the hostname + frees the slot). */
  remove(hostname: string): Promise<{ hostname: string; removed: boolean }>;
  /** The hostnames currently ready (trusted) for this app — owner + tenant. */
  list(): Promise<{ hosts: string[] }>;
  /** Search domain availability + pricing to buy. A `query` with a dot is an
   *  exact check ("acme.com"); a bare keyword ("acme") returns suggestions.
   *  Prices are what your workspace is billed, in dollars. */
  search(
    query: string,
    opts?: { suggest?: boolean; tldFilter?: string[] },
  ): Promise<{ results: DomainAvailability[] }>;
  /** REGISTER (buy) a domain for your end-customer. Your workspace is billed
   *  the price `search` gave, and the purchase cannot be refunded; requires a
   *  paid plan. Buying does not by itself serve the app: attach a host with
   *  `add()` afterward. The platform writes that host's DNS records. */
  register(
    domainName: string,
    opts?: RegisterDomainOptions,
  ): Promise<RegisteredDomainResult>;
}

/** Options for {@link Agents.run}. */
export interface AgentRunOptions {
  /** The message for this turn. */
  input: string;
  /** Continue this run. It must belong to `as.userId` and this agent. */
  runId?: string;
  /** Display title, stored on a new run. */
  title?: string;
  /**
   * The user the run belongs to and runs as. The run shows up in that
   * user's synced `AgentRun`/`AgentMessage` rows. `admin: true` also
   * gives the run admin rights (needed for an agent declared
   * `auth: "admin"`), and is allowed only when the caller is an admin.
   */
  as: { userId: string; admin?: boolean };
  /**
   * JSON the agent's tool handlers receive as `run.context` (their third
   * argument), for example the conversation a webhook turn belongs to.
   * Stored on the run as `AgentRun.context`, so later turns of the run
   * see it too. The run's owner can read it; do not put secrets in it.
   */
  context?: Record<string, unknown>;
}

/**
 * Run an `agent()` from server code. See {@link ActionCtx.agents}.
 */
export interface Agents {
  /**
   * Run agent `name` (its file name in `functions/`) as `options.as`.
   * Resolves with the agent's result once the turn finishes, like a
   * `streamFn` call's final `result` event. The agent's tokens are not
   * streamed to this caller; they are in the run's `AgentMessage` rows.
   *
   * Only server code can do this: the calling action must be
   * `internal: true` (jobs, workflows, scheduled work) or run with admin
   * rights (an admin session, or a webhook after `ctx.auth.elevate`).
   * Otherwise it throws `AGENT_RUN_FORBIDDEN`.
   */
  run(name: string, options: AgentRunOptions): Promise<import("./agent").AgentResult>;
}

export interface ActionCtx<R extends AuthRequirement = "optional"> {
  auth: AuthInfo<R>;
  stream: Stream;
  scheduler: Scheduler;
  /** Send transactional email via the runtime's configured provider. */
  email: EmailSender;
  /** Provider-abstracted LLM client. */
  llm: Llm;
  /** Server-originated realtime push — see {@link Rooms}. */
  rooms: Rooms;
  /** Per-user OAuth connection registry. */
  connections: Connections;
  /** Durable workflows: start / deliver events — see {@link Workflows}. */
  workflows: Workflows;
  /** Application audit log — see {@link Audit}. */
  audit: Audit;
  /** API keys for the app's own users, from server code — see {@link ApiKeys}. */
  apiKeys: ApiKeys;
  /** Run an `agent()` as a named user from server code — see {@link Agents}. */
  agents: Agents;
  /** Attach / register custom domains for your app's OWN end-customers
   *  (platform domains) — see {@link Domains}. Cloud-only. */
  domains: Domains;
  /** Environment variables / secrets. */
  env: Record<string, string>;
  /** Signed file-download URLs — see {@link Files}. */
  files: ActionFiles;
  /** A row's live CRDT document, as Loro bytes — see {@link Crdt}. */
  crdt: Crdt;
  /** Shard tickets, reads, and start/stop — see {@link Shards}. */
  shards: Shards;
  /** The machines of a service declared with `per` — see {@link Services}. */
  services: Services;
  /** Run a registered query within its own read transaction. */
  runQuery<T = unknown>(
    fnName: string,
    args: Record<string, unknown>
  ): Promise<T>;
  /** Run a registered mutation within its own write transaction. */
  runMutation<T = unknown>(
    fnName: string,
    args: Record<string, unknown>
  ): Promise<T>;
  /** Create a typed error. */
  error(code: string, message: string): Error;
  /** Assert org membership (optionally a role) — see {@link RequireMember}. */
  requireMember: RequireMember;
  /**
   * Fires when the host cancels this call (idle timeout exceeded).
   * Thread it into `fetch(url, { signal: ctx.signal })` or SDK calls so
   * a cancelled call stops its outbound work too — the runtime already
   * makes every later `ctx.*` call throw `CALL_CANCELLED`. Optional
   * because older hosts don't send cancel frames.
   */
  signal?: AbortSignal;
  /**
   * HTTP request metadata — present only when the action was invoked via
   * a `defineRoute` HTTP binding. Missing when the action is called from
   * another action (`ctx.runAction`), a job, or the function dashboard.
   *
   * Use this to verify webhook signatures (Stripe, GitHub, Slack) that
   * require the raw request body — `rawBody` is the exact bytes the
   * signer signed, NOT the parsed JSON.
   *
   * ```ts
   * export default action({
   *   async handler(ctx) {
   *     const sig = ctx.request?.headers["stripe-signature"];
   *     stripe.webhooks.constructEvent(ctx.request!.rawBody, sig!, secret);
   *   },
   * });
   * ```
   */
  request?: RequestInfo;
  /**
   * Build a raw HTTP response. When an action called through
   * `/api/webhooks/<name>` returns it, the route sends this status,
   * content type, headers, and body instead of JSON. Other routes return
   * it as ordinary JSON data. Throws on an invalid status or header.
   *
   * ```ts
   * // Twilio expects TwiML, not JSON.
   * return ctx.response({ contentType: "text/xml", body: "<Response/>" });
   * ```
   */
  response(init?: RawResponseInit): RawResponse;
}

/** HTTP request metadata available on an action's ctx when invoked via an
 *  HTTP route binding. Header names are lowercased. */
export interface RequestInfo {
  method: string;
  /** Request path with the query string, as received. */
  path: string;
  /**
   * The full URL the client requested: scheme, host, path, and query.
   * Behind a proxy, the host comes from `X-Forwarded-Host` or `Host`
   * only when it is trusted (loopback, the `PYLON_PUBLIC_URL` host,
   * `PYLON_CANONICAL_HOST`, a `PYLON_TRUSTED_HOSTS` entry, or one of the
   * app's domains); otherwise the `PYLON_PUBLIC_URL` origin is used. Use
   * it to verify providers that sign the whole URL, such as Twilio.
   */
  url: string;
  headers: Record<string, string>;
  rawBody: string;
  /**
   * The client IP Pylon uses for rate limits and the audit log. It comes
   * from `PYLON_CLIENT_IP_HEADER` (`CF-Connecting-IP` counts only when the
   * connecting address is a Cloudflare edge), then `X-Forwarded-For` with
   * `PYLON_TRUST_PROXY_HOPS` trusted proxies, then the socket address. A
   * caller cannot set it with a header. `null` when the platform exposes no
   * client address.
   */
  clientIp: string | null;
}

// ---------------------------------------------------------------------------
// Function definition types
// ---------------------------------------------------------------------------

export type FnType = "query" | "mutation" | "action";

export interface FnDefinition<TArgs = unknown, TReturn = unknown> {
  type: FnType;
  args?: Record<string, Validator>;
  handler: (ctx: any, args: TArgs) => Promise<TReturn>;
  /**
   * When true, this function is reachable only via `ctx.runQuery()` /
   * `ctx.runMutation()` / `ctx.runAction()` from another function —
   * the public `/api/fn/<name>` endpoint refuses external calls.
   * The router enforces this; the runtime treats internal == external
   * for execution.
   */
  internal?: boolean;
  /**
   * Actions only: keep `/api/webhooks/<name>` open on a Stack0 Cloud app
   * with org-only access on. See `webhook` on `action()`.
   */
  webhook?: boolean;
  /**
   * Auth requirement enforced by the runtime before the handler is
   * invoked. Defaults to `"user"` — every function is signed-in only
   * unless explicitly opted out via `auth: "public"`. See [`AuthMode`].
   */
  auth?: AuthMode;
  /**
   * Max wall-clock seconds this function may run before the runtime
   * recycles its worker. Defaults to `PYLON_FN_CALL_TIMEOUT` (30s).
   * Raise for legitimately long-running work; also lifts the wedge
   * backstop while the call is in flight. See the `timeout` option docs.
   */
  timeout?: number;
}

// ---------------------------------------------------------------------------
// Validators
// ---------------------------------------------------------------------------

declare const validatorType: unique symbol;
declare const validatorOptional: unique symbol;

/**
 * Runtime validator carrying its validated TypeScript type.
 *
 * The symbol properties are type-only markers: they emit no runtime data and
 * let the function constructors derive handler arguments from an `args` schema.
 */
export interface Validator<
  T = unknown,
  TOptional extends boolean = boolean,
> {
  type: string;
  optional?: boolean;
  readonly [validatorType]?: T;
  readonly [validatorOptional]?: TOptional;
  /** For v.id("tableName") */
  table?: string;
  /** For v.array(v.string()) */
  items?: Validator;
  /** For v.object({...}) */
  fields?: Record<string, Validator>;
  /** For v.union(...) */
  variants?: Validator[];
  /** For v.literal("value") */
  value?: unknown;
}

/** Any validator accepted in an argument schema. */
export type AnyValidator = Validator<any, boolean>;

/** A function argument schema keyed by argument name. */
export type ValidatorSchema = Record<string, AnyValidator>;

/** Extract the value accepted by a validator. */
export type InferValidator<TValidator extends AnyValidator> =
  TValidator extends Validator<infer TValue, boolean> ? TValue : never;

type OptionalValidatorKeys<TSchema extends ValidatorSchema> = {
  [TKey in keyof TSchema]-?: TSchema[TKey] extends Validator<any, true>
    ? TKey
    : never;
}[keyof TSchema];

type RequiredValidatorKeys<TSchema extends ValidatorSchema> = Exclude<
  keyof TSchema,
  OptionalValidatorKeys<TSchema>
>;

/** Derive a handler argument object from a validator schema. */
export type InferArgs<TSchema extends ValidatorSchema> = {
  [TKey in RequiredValidatorKeys<TSchema>]: InferValidator<TSchema[TKey]>;
} & {
  [TKey in OptionalValidatorKeys<TSchema>]?: InferValidator<TSchema[TKey]>;
};
