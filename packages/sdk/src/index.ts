// ---------------------------------------------------------------------------
// Route modes
// ---------------------------------------------------------------------------

export type { RouteMode } from "./route";
import type { RouteDefinition } from "./route";

// ---------------------------------------------------------------------------
// Field types
// ---------------------------------------------------------------------------

export type FieldType =
  | "string"
  | "int"
  | "float"
  | "bool"
  | "datetime"
  | "richtext"
  | "json"
  | `id(${string})`
  | `vector(${number})`;

// ---------------------------------------------------------------------------
// Field builder
// ---------------------------------------------------------------------------

/**
 * CRDT container override for a field. Wire format is the kebab-case
 * string each variant maps to (`"text"`, `"counter"`, `"movable-list"`,
 * etc.). Mirror of `pylon_kernel::CrdtAnnotation` on the Rust side.
 *
 * - `"text"` upgrades a `string` to LoroText (collaborative
 *   character-level merge instead of LWW).
 * - `"counter"` flips an `int` / `float` to LoroCounter so concurrent
 *   increments add instead of stomping each other.
 * - `"list"`, `"movable-list"`, `"tree"` are reserved for ordered /
 *   reorderable / hierarchical collections — wire format locked in,
 *   server-side projection still pending implementation.
 * - `"prosemirror"` makes a `richtext` or `json` field a ProseMirror
 *   (Tiptap) document that editors merge character by character. Bind an
 *   editor with `@pylonsync/loro/prosemirror`; the row reads the document
 *   as ProseMirror JSON, and a write replaces the whole document.
 * - `"lww"` is explicit (matches the default for most scalar types).
 */
export type CrdtAnnotation =
  | "lww"
  | "text"
  | "counter"
  | "list"
  | "movable-list"
  | "tree"
  | "prosemirror";

/**
 * Insert-time default marker stored on a field definition. Apps never
 * construct these directly — they come from `.default(v)` / `.defaultNow()`
 * / `.owner()` on a field builder. The runtime + codegen read them.
 */
export type DefaultMarker =
  | { kind: "value"; value: unknown }
  | { kind: "now" }
  | { kind: "owner" };

export interface FieldDefinition {
  type: FieldType;
  optional: boolean;
  unique: boolean;
  /** CRDT container override. Omitted entirely for the default
   *  (LWW for scalars, LoroText for richtext). */
  crdt?: CrdtAnnotation;
  /**
   * When true, the field is **never serialized in HTTP responses**.
   * Use for secrets / billing-side identity / hashes that the server
   * needs to read internally but should never leak to clients.
   *
   * Stripped at every public read boundary:
   * - `GET /api/entities/<entity>` (list)
   * - `GET /api/entities/<entity>/<id>` (single row)
   * - `GET /api/auth/session` (User row projection)
   * - Sync push deltas
   *
   * Still readable from inside server functions via `ctx.db.*` —
   * the framework trusts your handler logic to decide what to
   * return. If you pass the row through unmodified to the client,
   * the field IS still stripped at the function-response boundary,
   * provided the value is a plain row from `ctx.db.get` (which
   * tags it with the entity name so the boundary knows what to
   * filter).
   *
   * `passwordHash` on every User entity is implicitly serverOnly
   * even without this annotation, by the framework's hardcoded
   * convention. New apps should still mark it explicitly so the
   * intent shows up in the schema.
   */
  serverOnly?: boolean;
  /**
   * When true, the field is stripped from every REPLICATION surface —
   * snapshot pull, delta pull, WS change fanout, `sync=1` cursor
   * fetches — but stays on direct reads (entity get/list, queries,
   * SSR serverData) and inside server functions.
   *
   * This is the "heavy but not secret" modifier: a large JSON/blob
   * column (render plans, slide decks, generated markdown) should not
   * ride into every browser's replica on every sync, but the detail
   * view that needs it can still fetch it by id. Contrast
   * `serverOnly`, which hides a field from ALL client surfaces.
   */
  syncOmit?: boolean;
  /**
   * Longest value the field accepts, in characters (Unicode code
   * points). Set with `field.string().max(n)` or
   * `field.richtext().max(n)`. The server rejects a longer value with
   * `FIELD_TOO_LONG` on every write path: the entity API, sync push,
   * `ctx.db` in functions, and collaborative (CRDT) edits.
   */
  maxLength?: number;
  /**
   * When true, the field is left out of the automatic full-text index
   * that backs `$search`. An entity `search` config that lists the
   * field in `text` fails at boot. The value is still stored, synced,
   * and returned.
   *
   * Use for text that nobody searches: ciphertext, tokens, base64 or
   * other encoded data. Indexing such values costs disk space and gives
   * no useful matches.
   */
  unsearchable?: boolean;
  /**
   * When true, the field is **set on insert but cannot be changed
   * by client updates**. The framework rejects any `PATCH`/`PUT`
   * payload that mentions the field with a `READONLY_FIELD` error,
   * before policy evaluation. Admin contexts bypass this check (as
   * with all other framework gates), so migrations + ops scripts
   * can still rewrite owner-shaped fields.
   *
   * Use for identity-shaped columns that need to be settable at
   * creation but immutable after — `authorId`, `orgId`,
   * `createdBy`, `stripeCustomerId`. Closes the canonical IDOR
   * shape where a policy gates on `data.authorId == auth.userId`
   * but the attacker passes a different `authorId` in the update
   * payload to flip the row's ownership.
   *
   * Server-side writes (via `ctx.db.update` inside a function)
   * still go through — readonly only blocks the HTTP entity
   * routes (`PATCH /api/entities/<entity>/<id>`) and `/api/transact`.
   * Server code is trusted to enforce its own invariants.
   */
  readonly?: boolean;
  /**
   * When true, the field is AEAD-encrypted at rest. The framework
   * encrypts the value before writing to SQLite/Postgres and
   * decrypts on read. Cipher: ChaCha20-Poly1305. Key:
   * `PYLON_ENCRYPTION_KEY` env (32 bytes, hex or base64).
   *
   * Use for PII / secrets that must survive a DB-file leak: API
   * keys stored on rows, social security numbers, OAuth tokens.
   * Plaintext only exists inside the Pylon process.
   *
   * Restrictions:
   * - Encrypted fields are NOT queryable. `ctx.db.lookup` /
   *   `WHERE encryptedField = 'x'` always returns nothing because
   *   each write produces fresh ciphertext.
   * - Cannot combine with `unique: true`.
   * - Valid only on `string`, `richtext`, and JSON-shaped fields.
   *
   * Decryption pre-pass means rows written BEFORE the field was
   * annotated `encrypted: true` continue to read fine (passes
   * through as plaintext). Next write through the mutation
   * pipeline upgrades them to ciphertext.
   */
  encrypted?: boolean;
  /**
   * Insert-time default. Set via `.default(value)` / `.defaultNow()` /
   * `.owner()` on the field builder; recorded for the runtime + codegen.
   */
  default?: DefaultMarker;
  /**
   * Allowed values for `field.enum([...])` — recorded so codegen emits a
   * precise literal-union type instead of a wide `string`.
   */
  enumValues?: readonly string[];
}

interface FieldBuilder {
  readonly _def: FieldDefinition;
  optional(): FieldBuilder;
  unique(): FieldBuilder;
  /**
   * Override the CRDT container for this field. See [`CrdtAnnotation`]
   * for the full list. Most apps never call this — the default mapping
   * (string→LWW, richtext→LoroText, …) is the right answer.
   *
   * Example: `field.string().crdt("text")` upgrades a string to a
   * collaborative LoroText so two browser tabs editing the field
   * concurrently merge cleanly instead of last-write-wins.
   */
  crdt(annotation: CrdtAnnotation): FieldBuilder;
  /**
   * Mark the field as never-returned in HTTP responses. See
   * [`FieldDefinition.serverOnly`] for the full semantics.
   *
   * Example: `stripeCustomerId: field.string().serverOnly()` keeps
   * the Stripe customer id out of `/api/entities/Org/<id>` responses
   * while staying readable from `ctx.db.get` inside the
   * stripeWebhook action.
   */
  serverOnly(): FieldBuilder;
  /**
   * Keep the field out of client REPLICAS while leaving direct reads
   * intact. See [`FieldDefinition.syncOmit`] for the full semantics.
   *
   * Example: `slidesJson: field.string().syncOmit()` stops a multi-KB
   * render plan from streaming into every browser on every sync; the
   * editor still gets it via `db.get("Variant", id)`.
   */
  syncOmit(): FieldBuilder;
  /**
   * Cap the value at `n` characters (Unicode code points). String and
   * richtext fields only. See [`FieldDefinition.maxLength`].
   *
   * Example: `bio: field.string().max(280)` stops any client, guests
   * included, from storing a longer bio that every other client would
   * then sync.
   */
  max(n: number): FieldBuilder;
  /**
   * Keep the field out of the automatic full-text index. String and
   * richtext fields only. See [`FieldDefinition.unsearchable`].
   *
   * Example: `body: field.string().unsearchable()` stops base64
   * ciphertext from being indexed for `$search`.
   */
  unsearchable(): FieldBuilder;
  /**
   * Mark the field as set-on-insert-only. See [`FieldDefinition.readonly`]
   * for the full semantics.
   *
   * Example: `authorId: field.id("User").readonly()` lets the framework
   * reject any `PATCH` payload trying to rewrite the row's author —
   * closes the IDOR-via-update-payload class.
   */
  readonly(): FieldBuilder;
  /**
   * Mark the field as AEAD-encrypted at rest. See
   * [`FieldDefinition.encrypted`] for the full semantics +
   * restrictions.
   *
   * Example: `apiKey: field.string().serverOnly().encrypted()`
   * keeps the key out of HTTP responses AND encrypts the bytes
   * sitting in SQLite.
   */
  encrypted(): FieldBuilder;
  /**
   * Mark the field as the row's **owner** — the framework stamps it
   * with `auth.userId` on every insert and refuses any client attempt
   * to set it to a different user. This is what makes *optimistic,
   * local-first writes the default* for owned data: the client can
   * `db.insert("Offer", { buyerId, … })` directly (paints the row in
   * the local store instantly, no server round-trip) and still be
   * secure — the server overwrites/validates the owner from the
   * session, so a forged `buyerId` is rejected before it ever lands.
   *
   * Concretely `.owner()`:
   * - on **insert**, fills the field from `auth.userId` when omitted,
   *   and rejects a non-admin caller who supplies a *different*
   *   non-empty value (`OWNER_MISMATCH`, 403) — closing the IDOR
   *   shape where a policy gates on `data.ownerId == auth.userId`
   *   but the attacker just sends someone else's id;
   * - on **update**, behaves like [`readonly`] — the owner can't be
   *   reassigned through the HTTP entity routes.
   *
   * Reach for this instead of writing a server function whenever the
   * only server-authoritative part of a create is "who made it":
   * `authorId`, `buyerId`, `sellerId`, `createdBy`, `userId`. Guests
   * count — their stable guest id is stamped. Admin contexts may set
   * an explicit value (migrations, tooling).
   *
   * Example: `sellerId: field.string().owner()` lets a listing be
   * created with a plain optimistic `db.insert` while the seller id
   * stays unspoofable.
   */
  owner(): FieldBuilder;
  /**
   * Set a static insert-time default, recorded for the runtime +
   * codegen. Example: `enabled: field.bool().default(true)`.
   */
  default(value: unknown): FieldBuilder;
  /**
   * Default a datetime field to insert-time `now()`. Example:
   * `createdAt: field.datetime().defaultNow()`.
   */
  defaultNow(): FieldBuilder;
}

function createFieldBuilder(type: FieldType): FieldBuilder {
  return buildField({ type, optional: false, unique: false });
}

function buildField(def: FieldDefinition): FieldBuilder {
  return {
    _def: def,
    optional() {
      return buildField({ ...def, optional: true });
    },
    unique() {
      return buildField({ ...def, unique: true });
    },
    crdt(annotation) {
      return buildField({ ...def, crdt: annotation });
    },
    serverOnly() {
      return buildField({ ...def, serverOnly: true });
    },
    syncOmit() {
      return buildField({ ...def, syncOmit: true });
    },
    max(n: number) {
      if (def.type !== "string" && def.type !== "richtext") {
        throw new Error(
          `.max(n) applies to field.string() and field.richtext(), not ${def.type}`,
        );
      }
      if (!Number.isInteger(n) || n < 1 || n > 0xffffffff) {
        throw new Error(`.max(n): n must be a positive integer, got ${n}`);
      }
      return buildField({ ...def, maxLength: n });
    },
    unsearchable() {
      if (def.type !== "string" && def.type !== "richtext") {
        throw new Error(
          `.unsearchable() applies to field.string() and field.richtext(), not ${def.type}`,
        );
      }
      return buildField({ ...def, unsearchable: true });
    },
    readonly() {
      return buildField({ ...def, readonly: true });
    },
    encrypted() {
      return buildField({ ...def, encrypted: true });
    },
    owner() {
      // Dynamic default filled by the auth-aware pipeline; also lock
      // the field on update so ownership can't be reassigned via PATCH.
      return buildField({ ...def, readonly: true, default: { kind: "owner" } });
    },
    default(value: unknown) {
      return buildField({ ...def, default: { kind: "value", value } });
    },
    defaultNow() {
      return buildField({ ...def, default: { kind: "now" } });
    },
  };
}

// Both naming conventions ("bool"/"boolean", "float"/"number") are
// accepted here to match the validator side (`@pylonsync/functions`,
// where `v.bool/v.boolean` and `v.float/v.number` are aliases). Keeping
// both forms alive eliminates a real class of 'module fails to load'
// bugs caused by guessing which camp the API falls into.
export const field = {
  string: () => createFieldBuilder("string"),
  int: () => createFieldBuilder("int"),
  float: () => createFieldBuilder("float"),
  /** Alias for `field.float()`. Lets either name work. */
  number: () => createFieldBuilder("float"),
  bool: () => createFieldBuilder("bool"),
  /** Alias for `field.bool()`. Lets either name work. */
  boolean: () => createFieldBuilder("bool"),
  datetime: () => createFieldBuilder("datetime"),
  richtext: () => createFieldBuilder("richtext"),
  /**
   * Arbitrary JSON value (object, array, or scalar), stored as a real
   * column. Parsed-on-read everywhere: the entity API, `serverData`,
   * `ctx.db`, and sync change events all carry the parsed value — never
   * a string to `JSON.parse` yourself. On CRDT entities the whole value
   * is one LWW register (concurrent writers converge on one writer's
   * value; use `crdt: "list"`/`"tree"` or separate entities for
   * mergeable structure). Not searchable and not encryptable.
   */
  json: () => createFieldBuilder("json"),
  id: (target: string) => createFieldBuilder(`id(${target})`),
  /**
   * `field.vector(1536)` — a fixed-dimension embedding, written as
   * `number[]` and stored as a packed float array (BLOB in SQLite,
   * BYTEA in Postgres). Query it with `ctx.db.vectorSearch(entity,
   * { field, vector, limit })` — exact nearest-neighbor, cosine by
   * default.
   *
   * Vector fields are always server-only: a 1536-dim embedding is
   * 6KB+ per row and belongs to server-side retrieval, not client
   * replicas or HTTP responses. Inserts/updates validate the exact
   * dimension count and reject NaN/Infinity elements.
   */
  vector: (dims: number) => {
    if (!Number.isInteger(dims) || dims < 1 || dims > 8192) {
      throw new Error(
        `field.vector(dims): dims must be an integer in 1..8192, got ${dims}`
      );
    }
    return createFieldBuilder(`vector(${dims})`);
  },
  /**
   * `field.enum(["pending", "paid", "failed"])` — stored as a string with
   * allowed-values metadata so codegen emits a precise literal union
   * (`"pending" | "paid" | "failed"`) instead of a wide `string`.
   */
  enum: (values: readonly string[]) =>
    buildField({
      type: "string",
      optional: false,
      unique: false,
      enumValues: values,
    }),
};

// ---------------------------------------------------------------------------
// Entity builder
// ---------------------------------------------------------------------------

export interface IndexDefinition {
  name: string;
  fields: string[];
  unique: boolean;
  /**
   * Optional SQL predicate. When set, the framework emits a *partial*
   * index — `CREATE [UNIQUE] INDEX … WHERE <predicate>` — so the index
   * (and any uniqueness constraint) only applies to rows matching the
   * predicate.
   *
   * Use case: enforce "max 1 hobby-tier org per user" without breaking
   * paid users who legitimately own many orgs:
   *
   * ```ts
   * indexes: [{
   *   name: "uniq_hobby_owner",
   *   fields: ["createdBy"],
   *   unique: true,
   *   where: "plan = 'hobby'",
   * }]
   * ```
   *
   * The predicate is passed straight through to the database. Both
   * SQLite and Postgres accept this syntax — write SQL the underlying
   * engine understands. Pylon does NOT validate or escape this string,
   * so DO NOT interpolate user input here.
   */
  where?: string;
}

export interface RelationDefinition {
  name: string;
  target: string;
  field: string;
  many?: boolean;
}

/**
 * Per-entity search config. Presence of this object on an entity
 * definition tells Pylon to create FTS5 + facet-bitmap shadow tables
 * on the next schema push and maintain them on every write.
 *
 * - `text`     – fields that participate in free-text MATCH (BM25).
 * - `facets`   – scalar fields (string / int / bool) that get live
 *                per-value counts via `db.useSearch`.
 * - `sortable` – fields the client may order results by. Any `sort`
 *                on a field not in this list is silently ignored.
 */
export interface SearchConfig {
  text?: string[];
  facets?: string[];
  sortable?: string[];
}

export interface EntityDefinition {
  name: string;
  fields: Record<string, FieldBuilder>;
  indexes?: IndexDefinition[];
  relations?: RelationDefinition[];
  search?: SearchConfig;
  /**
   * Client replication. Default `true` — the entity is bulk-snapshotted +
   * delta-streamed into every client's local replica. Set `false` for a large,
   * server-queried catalog (e.g. a 10k-row product table) the client reaches via
   * `db.useSearch` + by-id fetch instead of holding the whole table locally:
   * `sync: false` keeps it out of the replica entirely. Direct reads
   * (`/api/entities/X`, `/api/search/X`) and policies are unchanged.
   *
   * Pass an object to keep the entity live but bound WHICH rows replicate —
   * see {@link SyncScope}. That's the middle setting between "every row you
   * can read" and "nothing".
   */
  sync?: boolean | SyncScope;
  /**
   * Record every insert, update, and delete in the audit log: actor,
   * tenant, row id, and the names of changed fields (not their values).
   * Read it with `ctx.audit.list({ entity })` or `GET /api/admin/audit`.
   */
  audit?: boolean;
  /**
   * Delete rows once they pass a retention period. A system job runs
   * hourly; each deletion goes through the entity pipeline and is recorded
   * in the audit log as `retention.delete`. See {@link RetentionRule}.
   */
  retention?: RetentionRule;
  /**
   * Run an internal function after edits to a row land. See
   * {@link AfterEditHook}.
   */
  afterEdit?: AfterEditHook;
  /**
   * Per-row CRDT (Loro) documents. Default `true`: every write merges through
   * a document, and offline edits from several devices converge. Set `false`
   * for rows only the server writes and that nobody edits concurrently:
   * rollups, counters, metering windows, audit logs. Those pay a document read
   * and write on every change for nothing, and a row rewritten every few
   * minutes carries a snapshot that grows with each write.
   */
  crdt?: boolean;
}

/**
 * Bounded replication for an entity that should stay live but shouldn't ship
 * its whole history to every client.
 *
 * ```ts
 * entity("Message", { … }, {
 *   sync: { where: "data.roomId == auth.tenantId", limit: 5_000 },
 * })
 * ```
 *
 * `where` is the SAME expression language as policies (including
 * `exists(...)`), evaluated per row per caller. It is applied ON TOP of the
 * read policy, never instead of it — a scope can only remove rows from a
 * replica, so getting one wrong is a missing-data bug, never a leak.
 *
 * Applies to REPLICATION only: the snapshot, the sync engine's bootstrap, and
 * the change-log delta. Direct reads (`/api/entities/X`, `/api/search/X`) are
 * unchanged, exactly as with `sync: false`.
 *
 * A row that leaves scope is pushed to clients as a DELETE, so replicas evict
 * it rather than holding a copy that never updates again.
 */
export interface SyncScope {
  /** Policy-DSL predicate. Omit to bound by `limit` alone. */
  where?: string;
  /**
   * Hard ceiling on rows replicated per client for this entity. Belt to
   * `where`'s braces — a predicate that turns out not to bound growth still
   * can't flood a replica. Survives snapshot pagination.
   */
  limit?: number;
}

/**
 * Retention rule for an entity.
 *
 * - `{ field: "createdAt", after: "365d" }` deletes a row once `createdAt`
 *   is older than 365 days. Durations: `s`, `m`, `h`, `d`, `w`, `y`.
 * - `{ field: "deleteAfter" }` (no `after`) deletes a row once
 *   `deleteAfter` is in the past. Use it for a retention period per tenant:
 *   set `deleteAfter` on each row at insert.
 *
 * `field` is a `datetime` field, or an `int`/`float` field holding unix
 * milliseconds. Rows whose `hold` field (a `bool`) is true are kept, for
 * example under a legal hold.
 */
export interface RetentionRule {
  field: string;
  after?: string;
  hold?: string;
}

/**
 * An internal function that runs after edits to a row land: a search index,
 * a preview, a review queue.
 *
 * ```ts
 * entity("Document", { … }, { afterEdit: { fn: "indexDocument", delaySeconds: 5 } })
 * ```
 *
 * Any committed write to a row (an insert, an update, a live edit, a
 * delete) schedules `fn` with `{ id }`, to run at the end of the row's
 * current `delaySeconds` window; every edit in that window shares the run.
 * A row edited without pause gets one run per window. `fn` must be
 * `internal: true`; it runs without a user, like a cron target, and reads
 * the row itself (it may have been deleted). Runs are jobs: they survive a
 * restart, retry on failure, and show in `pylon jobs`.
 */
export interface AfterEditHook {
  fn: string;
  /** The window, in seconds. Default 5. */
  delaySeconds?: number;
}

export function entity(
  name: string,
  fields: Record<string, FieldBuilder>,
  options?: {
    indexes?: IndexDefinition[];
    relations?: RelationDefinition[];
    search?: SearchConfig;
    /** `false` to keep out of the replica, or a {@link SyncScope} to bound
     *  which rows reach it. Mirrors {@link EntityDefinition.sync} — this is
     *  the type callers actually hit, so the two must not drift. */
    sync?: boolean | SyncScope;
    /** `false` for server-written rows that need no CRDT document. Mirrors
     *  {@link EntityDefinition.crdt}. */
    crdt?: boolean;
    /** Record every write in the audit log. Mirrors
     *  {@link EntityDefinition.audit}. */
    audit?: boolean;
    /** Delete rows past a retention period. Mirrors
     *  {@link EntityDefinition.retention}. */
    retention?: RetentionRule;
    /** Run an internal function after edits land. Mirrors
     *  {@link EntityDefinition.afterEdit}. */
    afterEdit?: AfterEditHook;
  },
): EntityDefinition {
  return {
    name,
    fields,
    indexes: options?.indexes,
    relations: options?.relations,
    search: options?.search,
    sync: options?.sync,
    crdt: options?.crdt,
    audit: options?.audit,
    retention: options?.retention,
    afterEdit: options?.afterEdit,
  };
}

export function relation(def: RelationDefinition): RelationDefinition {
  return def;
}

// ---------------------------------------------------------------------------
// Route definition — lives in ./route so client bundles can import it
// without the Node-only discovery helpers below.
// ---------------------------------------------------------------------------

export { defineRoute } from "./route";
export type { AuthMode, RouteDefinition } from "./route";

// ---------------------------------------------------------------------------
// Query definition
// ---------------------------------------------------------------------------

export interface InputFieldDefinition {
  name: string;
  type: FieldType;
  optional?: boolean;
  /**
   * The argument also accepts `null`: `v.union(T, v.null())`, or a "json"
   * argument whose validator accepts null (`v.any()`, `v.json()`,
   * `v.null()`, a union with one of them).
   */
  nullable?: boolean;
}

export interface QueryDefinition {
  name: string;
  input?: InputFieldDefinition[];
  /**
   * The function's declarative auth gate ("public" | "user" | …), as the
   * router enforces it. Populated by `discoverFunctions()`; consumers
   * (the OpenAPI generator) use it to mark which endpoints need
   * credentials. Undefined means "not declared" — the runtime's default
   * is "user".
   */
  auth?: string;
}

export function query(
  name: string,
  options?: { input?: InputFieldDefinition[]; auth?: string }
): QueryDefinition {
  return { name, input: options?.input, auth: options?.auth };
}

// ---------------------------------------------------------------------------
// Action definition
// ---------------------------------------------------------------------------

export interface ActionDefinition {
  name: string;
  input?: InputFieldDefinition[];
  /** See `QueryDefinition.auth`. */
  auth?: string;
  /** Set by `discoverFunctions` for `agent()` definitions —
   *  `buildManifest` injects the AgentRun/AgentMessage entities when
   *  any action carries it, so templates that pass `actions:
   *  fns.actions` (rather than spreading the whole result) still get
   *  the injection. Not serialized into the manifest. */
  isAgent?: boolean;
  /**
   * Which write kind this was before the manifest's read/write split
   * collapsed mutations and actions into one bucket. Preserved so a
   * generated spec can tell them apart.
   */
  fnType?: "mutation" | "action";
}

export function action(
  name: string,
  options?: {
    input?: InputFieldDefinition[];
    auth?: string;
    fnType?: "mutation" | "action";
  }
): ActionDefinition {
  return {
    name,
    input: options?.input,
    auth: options?.auth,
    fnType: options?.fnType,
  };
}

// ---------------------------------------------------------------------------
// Policy definition
// ---------------------------------------------------------------------------

export interface PolicyDefinition {
  /** Optional — `buildManifest` auto-generates a name from the entity
   *  + a counter when the fluent `.policies(policy({...}))` chain
   *  omits one. Explicit names are still recommended for the
   *  procedural API since they appear in policy-denied error
   *  messages. */
  name?: string;
  entity?: string;
  action?: string;
  /**
   * Fallback allow expression — evaluated when a more-specific
   * allowRead/allowWrite/allowUpdate/allowDelete isn't set. Kept for
   * backwards compatibility with single-gate policies.
   */
  allow?: string;
  /** Overrides `allow` for reads (pull, list, get). */
  allowRead?: string;
  /** Overrides `allow` for inserts. Falls back to `allowWrite`. */
  allowInsert?: string;
  /** Overrides `allow`/`allowWrite` for updates. */
  allowUpdate?: string;
  /** Overrides `allow`/`allowWrite` for deletes. */
  allowDelete?: string;
  /** Shared fallback for any write when the specific rule is missing. */
  allowWrite?: string;
}

export function policy(def: PolicyDefinition): PolicyDefinition {
  return def;
}

// ---------------------------------------------------------------------------
// Plugin definition
// ---------------------------------------------------------------------------

export interface PluginDefinition {
  name: string;
  entities?: EntityDefinition[];
  hooks?: {
    beforeInsert?: (entity: string, data: Record<string, unknown>) => Record<string, unknown> | null;
    afterInsert?: (entity: string, id: string, data: Record<string, unknown>) => void;
    beforeUpdate?: (entity: string, id: string, data: Record<string, unknown>) => Record<string, unknown> | null;
    afterUpdate?: (entity: string, id: string, data: Record<string, unknown>) => void;
    beforeDelete?: (entity: string, id: string) => boolean;
    afterDelete?: (entity: string, id: string) => void;
  };
}

export function definePlugin(def: PluginDefinition): PluginDefinition {
  return def;
}

// ---------------------------------------------------------------------------
// Manifest generation
// ---------------------------------------------------------------------------

/**
 * Serialized form of `field.X().owner()`. Carried in a field's
 * `default` slot as a *dynamic* default — the value isn't known until
 * a request arrives, so the framework's auth-aware mutation pipeline
 * (OwnerStampPlugin, Rust side) fills it from `auth.userId` on insert
 * and rejects any client attempt to set it to a different user. The
 * storage-layer default-filler (`apply_field_defaults`) deliberately
 * skips this shape — it has no auth context, so it can't (and must
 * not) stamp an owner.
 *
 * `$auth: "userId"` is the only kind today; the object shape leaves
 * room for future auth-derived defaults (e.g. `{$auth:"tenantId"}`)
 * without another manifest migration.
 */
export interface OwnerDefaultSentinel {
  $auth: "userId";
}

export interface ManifestField {
  name: string;
  type: FieldType;
  optional: boolean;
  unique: boolean;
  /** CRDT container override; matches `pylon_kernel::CrdtAnnotation` on
   *  the Rust side. Omitted entirely when the field uses the default. */
  crdt?: CrdtAnnotation;
  /** Set when the field is `field.X().serverOnly()` — see
   *  [`FieldDefinition.serverOnly`]. Omitted by default so JSON
   *  manifests stay compact for unannotated apps. */
  serverOnly?: boolean;
  /** Set when the field is `field.X().syncOmit()` — see
   *  [`FieldDefinition.syncOmit`]. Omitted by default. */
  syncOmit?: boolean;
  /** Set by `.max(n)` — see [`FieldDefinition.maxLength`]. Omitted when
   *  the field has no limit. */
  maxLength?: number;
  /** Set when the field is `field.X().unsearchable()` — see
   *  [`FieldDefinition.unsearchable`]. Omitted by default. */
  unsearchable?: boolean;
  /** Set when the field is `field.X().readonly()` — see
   *  [`FieldDefinition.readonly`]. Omitted by default. */
  readonly?: boolean;
  /** Default value to fill on insert when the row omits this field.
   *  - `"now"`     → runtime stamps the current UTC time
   *  - `{$auth:…}` → a *dynamic* default the auth-aware mutation
   *                  pipeline fills (see [`OwnerDefaultSentinel`]).
   *                  Never stamped at the storage layer — the
   *                  OwnerStampPlugin fills + enforces it.
   *  - any literal → runtime stamps that exact value
   *  Maps to `field.X().defaultNow()` / `.default(value)` /
   *  `field.X().owner()`. */
  default?: "now" | string | number | boolean | null | OwnerDefaultSentinel;
  /** Allowed values for `field.enum([...])` — recorded so codegen
   *  can emit a literal-union type and runtime validation can
   *  reject out-of-set inserts. Plain `field.string()` doesn't
   *  carry this; only `field.enum()`. */
  enumValues?: readonly string[];
  /** Set when the field is `field.X().encrypted()` — AEAD-encrypted
   *  at rest. See [`FieldDefinition.encrypted`]. */
  encrypted?: boolean;
}

export interface ManifestIndex {
  name: string;
  fields: string[];
  unique: boolean;
  /** Optional partial-index predicate — see `IndexDefinition.where`. */
  where?: string;
}

export interface ManifestRelation {
  name: string;
  target: string;
  field: string;
  many?: boolean;
}

export interface ManifestEntity {
  name: string;
  fields: ManifestField[];
  indexes: ManifestIndex[];
  relations?: ManifestRelation[];
  /**
   * Mirrors `pylon_kernel::ManifestSearchConfig`. When present, the
   * runtime creates FTS5 + facet-bitmap shadow tables on schema push
   * and maintains them on every write.
   */
  search?: {
    text?: string[];
    facets?: string[];
    sortable?: string[];
  };
  /** Client replication; omitted when true (the default). `false` keeps the
   *  entity out of the client replica (snapshot + delta) — server-queried only. */
  sync?: boolean;
  /**
   * Replication scope, flattened out of {@link SyncScope}. Sibling keys
   * rather than a nested object so `sync` keeps its boolean shape on the
   * wire — an older binary reading this manifest still sees `sync: true`
   * and replicates everything, which is the right way for a version skew
   * to degrade.
   */
  sync_scope?: string;
  sync_limit?: number;
  /** CRDT mode; omitted when true (the runtime default). */
  crdt?: boolean;
  /** Audit every write; omitted when false. */
  audit?: boolean;
  /** Retention rule; omitted when unset. */
  retention?: RetentionRule;
  /** After-edit hook; omitted when unset. */
  after_edit?: { function: string; delay_secs: number };
}

export interface ManifestRoute {
  path: string;
  mode: string;
  query?: string;
  auth?: string;
  component?: string;
  layouts?: string[];
  /** "not-found" / "error" boundaries, or "route" form handlers; omitted for normal pages. */
  kind?:
    | "page"
    | "not-found"
    | "error"
    | "route"
    | "sitemap"
    | "robots"
    | "llms"
    | "og-image";
}

export interface ManifestInputField {
  name: string;
  type: FieldType;
  optional: boolean;
  unique: false;
  /** The argument also accepts `null`. Left out when false. */
  nullable?: boolean;
}

export interface ManifestQuery {
  name: string;
  input?: ManifestInputField[];
  /** Declarative auth gate as the router enforces it. Absent → "user". */
  auth?: string;
}

export interface ManifestAction {
  name: string;
  input?: ManifestInputField[];
  /** Declarative auth gate as the router enforces it. Absent → "user". */
  auth?: string;
  /** "mutation" or "action" — the manifest bucket holds both. */
  fn_type?: string;
  /** Each input that accepts null has `nullable`. Without it (a manifest
   *  from an older SDK), the router accepts null for every `json` input. */
  nullableInputs?: boolean;
}

export interface ManifestPolicy {
  name: string;
  entity?: string;
  action?: string;
  allow?: string;
  allowRead?: string;
  allowInsert?: string;
  allowUpdate?: string;
  allowDelete?: string;
  allowWrite?: string;
}

export const MANIFEST_VERSION = 1;

/** A recurring job: run a function on a cron schedule. Declared in the
 *  manifest via `cron(schedule, functionName)`; the runtime fires the named
 *  function with anonymous auth every time the schedule matches. Server-side
 *  `ctx.db.*` is trusted, so a maintenance handler reads/writes its entities
 *  directly without elevating. */
export interface ManifestCron {
  /** Standard 5-field cron expression, e.g. `"0 * * * *"` (every hour). */
  schedule: string;
  /** Name of the function (query/mutation/action) to run. Should be an
   *  `internal: true` function so it isn't also reachable over HTTP. */
  function: string;
  /** Optional human description, surfaced by `pylon status` / tooling. */
  description?: string;
}

/** A self-hosted web font. Declared via `font({...})`; at build the runtime
 *  fetches the family from Google Fonts, self-hosts the woff2 same-origin,
 *  generates `@font-face` + a size-adjusted fallback face (zero layout shift),
 *  and auto-injects the preload + faces into every SSR page's `<head>`. The app
 *  references the font through the CSS `variable`. */
export interface ManifestFont {
  /** Google Fonts family name, e.g. "Geist" or "Inter". */
  family: string;
  /** CSS custom property the app uses to apply the font, e.g. "--font-geist".
   *  Set `font-family: var(--font-geist)` (it resolves to the family + the
   *  size-adjusted fallback + your `fallback` stack). */
  variable: string;
  /** Weights to load — specific (`["400","500","700"]`) or a CSS2 range
   *  (`["300..700"]`). Defaults to `["400"]`. */
  weights?: string[];
  /** Styles to load. Defaults to `["normal"]`. */
  styles?: ("normal" | "italic")[];
  /** Unicode subsets, e.g. `["latin"]`. Defaults to `["latin"]`. */
  subsets?: string[];
  /** CSS `font-display`. Defaults to `"swap"`. */
  display?: "auto" | "block" | "swap" | "fallback" | "optional";
  /** Emit `<link rel="preload">` for the font files so the browser fetches
   *  them early. Defaults to `true`. */
  preload?: boolean;
  /** Fallback stack appended after the family + the adjusted fallback face,
   *  e.g. `["system-ui", "sans-serif"]`. Defaults to `["sans-serif"]`. */
  fallback?: string[];
  /** Generate a size-adjusted fallback `@font-face` (matching x-height +
   *  metrics) so there's no layout shift when the web font swaps in. Defaults
   *  to `true`. Serialized snake_case to match the kernel manifest wire shape. */
  adjust_font_fallback?: boolean;
}

export interface AppManifest {
  manifest_version: number;
  name: string;
  version: string;
  entities: ManifestEntity[];
  routes: ManifestRoute[];
  queries: ManifestQuery[];
  actions: ManifestAction[];
  policies: ManifestPolicy[];
  auth?: ManifestAuthConfig;
  /** App-level LLM provider config. Optional — env wins when set. */
  llm?: ManifestLlmConfig;
  /** Declared OAuth integrations. Auto-creates the `_Connection`
   *  entity at runtime boot. */
  connections?: ManifestConnection[];
  /** Recurring jobs — run a function on a cron schedule. */
  crons?: ManifestCron[];
  /** Self-hosted web fonts. Fetched + self-hosted at build; preload +
   *  `@font-face` auto-injected into the SSR `<head>`. */
  fonts?: ManifestFont[];
  /** Environment variables this app cannot run correctly without.
   *  `pylon deploy` refuses to ship when one is missing from the
   *  project's secrets. */
  requiredEnv?: ManifestRequiredEnv[];
  /** Production build settings (`pylon build`). */
  build?: BuildConfig;
  /** Realtime shard kinds whose simulation is a WebAssembly module. */
  shards?: ManifestShard[];
  /** Processes that run beside the app on their own machine. */
  services?: ManifestService[];
  /** Installable app that opens without a network. See `OfflineConfig`. */
  offline?: ManifestOffline;
}

/**
 * Make the app installable on a phone's home screen and able to open with
 * no network. Pylon generates `/manifest.webmanifest`, serves a service
 * worker at `/pylon-sw.js`, and registers it in production.
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   offline: {
 *     name: "Veritas Field Sales",
 *     shortName: "Field Sales",
 *     icons: [
 *       { src: "/icons/192.png", sizes: "192x192", type: "image/png" },
 *       { src: "/icons/512.png", sizes: "512x512", type: "image/png" },
 *     ],
 *     themeColor: "#0b2545",
 *     backgroundColor: "#ffffff",
 *     startUrl: "/leads",
 *     routes: ["/leads", "/leads/[id]", "/map"],
 *   },
 * });
 * ```
 *
 * A route listed in `routes` must render its data with `db.useQuery` (the
 * local replica), not `serverData`: offline there is no server to read
 * from. It must also not read `props.auth`, `props.headers` or
 * `props.cookies` while it renders; read `props.session.exists` for a
 * signed-in check, and `useSession()` for the user. The service worker only
 * keeps a page whose HTML is the same for every signed-in user, and
 * `pylon lint` warns about an offline route that reads `serverData`.
 */
export interface OfflineConfig {
  /** The app name on the install prompt and the splash screen. */
  name: string;
  /** The name under the home-screen icon. Default: `name`. */
  shortName?: string;
  description?: string;
  /** Icons for the home screen, served by this app (files in `public/`).
   *  Give at least a 192x192 and a 512x512 PNG. */
  icons?: ManifestOfflineIcon[];
  /** Color of the browser UI around the app. */
  themeColor?: string;
  /** Color of the splash screen while the app loads. */
  backgroundColor?: string;
  /** The page the installed app opens on. Default `"/"`. */
  startUrl?: string;
  /** Default `"standalone"` (no browser UI). */
  display?: "standalone" | "fullscreen" | "minimal-ui" | "browser";
  /** Route patterns that open with no network, such as `"/leads"` and
   *  `"/leads/[id]"`. Default: the start URL only. The start URL is always
   *  included. */
  routes?: string[];
}

/** One home-screen icon. */
export interface ManifestOfflineIcon {
  /** A path on this app, such as `"/icons/192.png"`. */
  src: string;
  /** `"192x192"`, or several sizes separated by spaces. */
  sizes: string;
  /** MIME type, such as `"image/png"`. */
  type?: string;
  /** `"any"`, `"maskable"`, `"monochrome"`, or several separated by spaces. */
  purpose?: string;
}

/** `OfflineConfig` with its defaults filled, as written to the manifest. */
export interface ManifestOffline {
  name: string;
  shortName?: string;
  description?: string;
  icons?: ManifestOfflineIcon[];
  themeColor?: string;
  backgroundColor?: string;
  startUrl: string;
  display: "standalone" | "fullscreen" | "minimal-ui" | "browser";
  routes: string[];
}

const OFFLINE_DISPLAYS = ["standalone", "fullscreen", "minimal-ui", "browser"];
const ICON_PURPOSES = ["any", "maskable", "monochrome"];

/** A path on this origin: one leading "/", no backslash. */
function isSameOriginPath(s: unknown): s is string {
  return (
    typeof s === "string" &&
    s.startsWith("/") &&
    !s.startsWith("//") &&
    !s.includes("\\")
  );
}

/** Validate `offline` and fill its defaults. Throws on a value the runtime
 *  cannot use. */
export function normalizeOfflineConfig(config: OfflineConfig): ManifestOffline {
  const fail = (msg: string): never => {
    throw new Error(`buildManifest: offline.${msg}`);
  };
  if (typeof config?.name !== "string" || config.name.trim() === "") {
    fail("name must be a non-empty string");
  }
  for (const key of ["shortName", "description", "themeColor", "backgroundColor"] as const) {
    const v = config[key];
    if (v !== undefined && (typeof v !== "string" || v.trim() === "")) {
      fail(`${key} must be a non-empty string`);
    }
  }
  const startUrl = config.startUrl ?? "/";
  if (!isSameOriginPath(startUrl)) {
    fail(`startUrl must be a path on this app, such as "/" or "/leads"`);
  }
  const display = config.display ?? "standalone";
  if (!OFFLINE_DISPLAYS.includes(display)) {
    fail(`display must be one of ${OFFLINE_DISPLAYS.map((d) => `"${d}"`).join(", ")}`);
  }
  if (config.routes !== undefined && !Array.isArray(config.routes)) {
    fail("routes must be a list of route paths");
  }
  for (const route of config.routes ?? []) {
    if (!isSameOriginPath(route) || route.includes("?") || route.includes("#")) {
      fail(`routes has ${JSON.stringify(route)}; use a route path such as "/leads" or "/leads/[id]"`);
    }
  }
  if (config.icons !== undefined && !Array.isArray(config.icons)) {
    fail("icons must be a list");
  }
  for (const icon of config.icons ?? []) {
    if (!isSameOriginPath(icon?.src)) {
      fail(`icons: src ${JSON.stringify(icon?.src)} must be a path on this app, such as "/icons/192.png"`);
    }
    if (typeof icon.sizes !== "string" || !/^(any|\d+x\d+)( (any|\d+x\d+))*$/.test(icon.sizes)) {
      fail(`icons: sizes ${JSON.stringify(icon.sizes)} must be like "192x192"`);
    }
    if (icon.type !== undefined && typeof icon.type !== "string") {
      fail("icons: type must be a string");
    }
    if (
      icon.purpose !== undefined &&
      (typeof icon.purpose !== "string" ||
        !icon.purpose.split(" ").every((p) => ICON_PURPOSES.includes(p)))
    ) {
      fail(`icons: purpose must be "any", "maskable" or "monochrome"`);
    }
  }
  // The start URL always opens offline: it is what the installed app opens.
  const startPath = startUrl.split(/[?#]/)[0];
  const routes = [startPath, ...(config.routes ?? []).filter((r) => r !== startPath)];
  return {
    name: config.name,
    ...(config.shortName ? { shortName: config.shortName } : {}),
    ...(config.description ? { description: config.description } : {}),
    ...(config.icons && config.icons.length > 0 ? { icons: config.icons } : {}),
    ...(config.themeColor ? { themeColor: config.themeColor } : {}),
    ...(config.backgroundColor ? { backgroundColor: config.backgroundColor } : {}),
    startUrl,
    display,
    routes,
  };
}

/**
 * Production build settings for `pylon build`. Dev (`pylon dev`) ignores the
 * browser settings; they apply to the artifact and to `pylon start` builds.
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   build: {
 *     target: ["chrome >= 90", "safari >= 14", "firefox >= 90"],
 *     polyfill: "usage",
 *     server: { external: ["sharp"] },
 *   },
 * });
 * ```
 */
export interface BuildConfig {
  /** Browser target for client JavaScript: an ECMAScript edition
   *  (`"es2018"` to `"es2022"`) or browserslist queries. Unset: modern
   *  output, no lowering. Needs `@swc/core` and `browserslist` in the app's
   *  devDependencies. The client runtime needs ES modules and dynamic
   *  `import()`, so browsers older than Chrome 63, Firefox 67, and Safari
   *  11.1 cannot run it at any target. */
  target?: string | string[];
  /** core-js polyfills for `target`. `"usage"` adds the features the bundle
   *  uses; `"entry"` adds every feature the target lacks. Needs `core-js` in
   *  the app's dependencies. Default `false`. */
  polyfill?: false | "usage" | "entry";
  css?: {
    /** CSS target (prefixes, nesting, color syntax), same forms as
     *  `target`. Default: `target`. Needs `lightningcss` and `browserslist`. */
    target?: string | string[];
  };
  /** Emit source maps for the client and server bundles. Default `false`. */
  sourcemap?: boolean;
  server?: {
    /** Bundle npm packages into the server output. `false` ships every
     *  dependency in `server/node_modules`. Default `true`. */
    bundle?: boolean;
    /** Packages to leave out of the server bundle and ship in
     *  `server/node_modules` with their dependencies: native modules and
     *  packages that read their own files at run time. */
    external?: string[];
  };
  /** Project files or directories to copy into the artifact, for files the
   *  app reads from disk at run time (content/, data/). `public/` and image
   *  files under `app/` are always copied. */
  include?: string[];
}

/** Throws when `build` has a value `pylon build` cannot use. */
function validateBuildConfig(build: BuildConfig): void {
  const fail = (msg: string): never => {
    throw new Error(`buildManifest: build.${msg}`);
  };
  const checkTarget = (t: unknown, field: string) => {
    if (t === undefined) return;
    const list = Array.isArray(t) ? t : [t];
    if (list.length === 0 || list.some((x) => typeof x !== "string" || x.trim() === "")) {
      fail(`${field} must be a non-empty string or a list of non-empty strings`);
    }
  };
  checkTarget(build.target, "target");
  checkTarget(build.css?.target, "css.target");
  const pf = build.polyfill;
  if (pf !== undefined && pf !== false && pf !== "usage" && pf !== "entry") {
    fail(`polyfill must be false, "usage", or "entry"`);
  }
  if (pf && build.target === undefined) {
    fail(`polyfill needs build.target (the browsers to polyfill for)`);
  }
  if (build.sourcemap !== undefined && typeof build.sourcemap !== "boolean") {
    fail(`sourcemap must be a boolean`);
  }
  if (build.server?.bundle !== undefined && typeof build.server.bundle !== "boolean") {
    fail(`server.bundle must be a boolean`);
  }
  for (const [field, list] of [
    ["server.external", build.server?.external],
    ["include", build.include],
  ] as const) {
    if (list === undefined) continue;
    if (!Array.isArray(list) || list.some((x) => typeof x !== "string" || x === "")) {
      fail(`${field} must be a list of non-empty strings`);
    }
  }
}

/** One realtime shard kind. See {@link shard}. */
export interface ManifestShard {
  /** The kind name `ctx.shards.create(kind, id)` takes. */
  name: string;
  /** The compiled module, relative to the app root. */
  wasm: string;
  /** A Cargo crate, relative to the app root, that `pylon shards build`
   *  compiles to `wasm`. `pylon dev` runs that build at start. */
  crate?: string;
  /** Snapshot and input codec. Default `"json"`. */
  codec?: "json" | "msgpack";
  /** Ticks per second. `0` ticks only when inputs arrive. Default 20. */
  tickRate?: number;
  /** Pass `tick` a constant `1 / tickRate` instead of the measured time,
   *  so a replay gives the same result. Default `true`. */
  fixedTimestep?: boolean;
  /** Subscribers one shard admits. Default 256. */
  maxSubscribers?: number;
  /** Shards of this kind that may run at once. Default 64. */
  maxInstances?: number;
  /** Memory cap per shard, in MiB. Default 64. */
  memoryMb?: number;
  /** CPU time budget for the module in one tick (its inputs, `tick`, and
   *  the snapshots) or one authorize call, in milliseconds. It counts only
   *  the time the module's code runs: not the host's work, and not time the
   *  machine makes the tick wait for a CPU. A tick that uses more stops the
   *  shard. Default 100. */
  tickBudgetMs?: number;
  /** Stop a shard after this many seconds with no subscribers and no
   *  inputs. `0` never stops it. Default 90. */
  idleShutdownSecs?: number;
  /** Per-subscriber input limits. */
  input?: {
    /** Sustained inputs per second. Default 120. */
    ratePerSec?: number;
    /** Inputs above the rate a subscriber may send in a burst. Default 240. */
    burst?: number;
    /** Inputs one subscriber may have queued. Default 256. */
    maxQueued?: number;
    /** Inputs applied per subscriber per tick. Default 32. */
    maxPerTick?: number;
  };
  /** A function to run when a shard of this kind ends, with
   *  `{ shardId, kind, reason }`. `reason` is `"stopped"`
   *  (`ctx.shards.stop`), `"idle"` (no subscribers for `idleShutdownSecs`),
   *  `"finished"`, or `"failed"`. It runs as a background job with admin
   *  auth, so it can be `internal: true`. A machine shutting down or moving
   *  the shard to another machine does not run it. */
  onStop?: string;
}

/**
 * Declare a realtime shard kind whose simulation is a WebAssembly module.
 * Build the module with the `pylon-shard-guest` Rust crate (or any
 * toolchain that implements its ABI). The stock `pylon` binary runs it, on
 * Pylon Cloud too.
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   shards: [
 *     shard({ name: "arena", wasm: "shards/arena.wasm", crate: "shards/arena", tickRate: 30 }),
 *   ],
 * });
 * ```
 *
 * A function starts a shard with `ctx.shards.create("arena", matchId, params)`
 * and mints tickets with `ctx.shards.ticket(matchId)`. Clients connect with
 * `useShard(matchId, { ticket })`.
 */
export function shard(def: ManifestShard): ManifestShard {
  validateShard(def);
  return def;
}

const SHARD_NAME = /^[A-Za-z][A-Za-z0-9_-]{0,63}$/;

/** Throws when a shard kind has a value the runtime cannot use. */
function validateShard(def: ManifestShard): void {
  const fail = (msg: string): never => {
    throw new Error(`shard(${JSON.stringify(def?.name ?? "")}): ${msg}`);
  };
  if (typeof def?.name !== "string" || !SHARD_NAME.test(def.name)) {
    fail("name must start with a letter and hold up to 64 letters, digits, '_', '-'");
  }
  const checkPath = (value: unknown, field: string) => {
    if (typeof value !== "string" || value === "") fail(`${field} must be a non-empty path`);
    const p = (value as string).replace(/\\/g, "/");
    if (p.startsWith("/") || /^[A-Za-z]:/.test(p) || p.split("/").includes("..")) {
      fail(`${field} must be relative to the app root, without ".."`);
    }
  };
  checkPath(def.wasm, "wasm");
  if (!def.wasm.endsWith(".wasm")) fail(`wasm must name a .wasm file`);
  if (def.crate !== undefined) checkPath(def.crate, "crate");
  if (def.codec !== undefined && def.codec !== "json" && def.codec !== "msgpack") {
    fail(`codec must be "json" or "msgpack"`);
  }
  if (def.fixedTimestep !== undefined && typeof def.fixedTimestep !== "boolean") {
    fail("fixedTimestep must be a boolean");
  }
  const checkInt = (value: unknown, field: string, min: number, max: number) => {
    if (value === undefined) return;
    if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max) {
      fail(`${field} must be an integer from ${min} to ${max}`);
    }
  };
  checkInt(def.tickRate, "tickRate", 0, 1000);
  checkInt(def.maxSubscribers, "maxSubscribers", 1, 1_000_000);
  checkInt(def.maxInstances, "maxInstances", 1, 100_000);
  checkInt(def.memoryMb, "memoryMb", 1, 4096);
  checkInt(def.tickBudgetMs, "tickBudgetMs", 1, 60_000);
  checkInt(def.idleShutdownSecs, "idleShutdownSecs", 0, 31_536_000);
  checkInt(def.input?.ratePerSec, "input.ratePerSec", 1, 100_000);
  checkInt(def.input?.burst, "input.burst", 1, 100_000);
  checkInt(def.input?.maxQueued, "input.maxQueued", 1, 100_000);
  checkInt(def.input?.maxPerTick, "input.maxPerTick", 1, 100_000);
  if (def.onStop !== undefined && (typeof def.onStop !== "string" || def.onStop === "")) {
    fail("onStop must be a function name");
  }
}

/** One service. See {@link service}. */
export interface ManifestService {
  /** Lowercase name, unique in the app: a letter, then up to 30 letters,
   *  digits or '-'. */
  name: string;
  /** The service's source directory, relative to the app root. */
  dir: string;
  /** Shell command that installs the service. It runs in the source
   *  directory on every deploy that changes the service. */
  setup?: string;
  /** Shell command that starts the HTTP server. It runs in the source
   *  directory and must listen on `port`. */
  start: string;
  /** The port the server listens on. Default 8080. */
  port?: number;
  /** Path that returns 2xx when the server is ready. The host calls it
   *  without credentials. Default "/". */
  healthPath?: string;
  /** App environment variable that receives the service's URL. Required
   *  without `per`, refused with it. */
  urlEnv?: string;
  /** Environment variable, set on the app and on the service, that holds a
   *  token the host generates. The service must check it on each request:
   *  the URL is public. Refused with `per`. */
  tokenEnv?: string;
  /** Project secrets the service may read, by name. */
  env?: string[];
  /** Plain environment values for the service. */
  vars?: Record<string, string>;
  /** Hosts the service may connect to (`"api.example.com"`,
   *  `"*.example.com"`). The app's own host is always allowed. Unset: any
   *  host. */
  allowHosts?: string[];
  /** Memory limit in MiB. Unset: the host's default. */
  memoryMb?: number;
  /** Keep the machine running with no requests. Default `false`: it sleeps
   *  when idle and the next request wakes it. Refused with `per`. */
  keepAwake?: boolean;
  /** An entity of the app. Set: the host runs one instance of the service,
   *  on its own machine, for each row. The first
   *  `ctx.services.instance(name, key)` for a key makes its instance, and
   *  the host deletes the instance when the row is deleted. Unset: one
   *  shared machine. */
  per?: string;
  /** The most instances that can exist at once, from 1 to 10000. Required
   *  with `per`. */
  maxInstances?: number;
  /** Delete an instance that was not used for this many days, from 1 to
   *  3650. Only with `per`. */
  deleteAfterIdleDays?: number;
}

/**
 * Declare a service: an HTTP server in any language that runs beside the app
 * on its own machine. `pylon deploy` ships its directory with the app. The
 * app reads the service's URL from `urlEnv` and sends the token in
 * `tokenEnv` with each request.
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   services: [
 *     service({
 *       name: "worker",
 *       dir: "services/worker",
 *       setup: "uv sync --frozen --no-dev",
 *       start: "uv run uvicorn worker.app:app --host 0.0.0.0 --port 8080",
 *       healthPath: "/health",
 *       urlEnv: "WORKER_URL",
 *       tokenEnv: "WORKER_TOKEN",
 *     }),
 *   ],
 * });
 * ```
 *
 * The service's environment holds `PORT`, the app's public address in
 * `PYLON_APP_URL` and `PYLON_APP_HOST`, the token, the project secrets named
 * in `env`, and `vars`.
 *
 * With `per`, the host runs one instance for each row of an entity. An
 * action reaches an instance with `ctx.services.instance(name, key)`, so
 * the service has no `urlEnv` and no `tokenEnv`:
 *
 * ```ts
 * service({
 *   name: "editor",
 *   dir: "services/editor",
 *   start: "bun run server.ts",
 *   per: "Film",
 *   maxInstances: 500,
 * })
 * ```
 */
export function service(def: ManifestService): ManifestService {
  validateService(def);
  return def;
}

const SERVICE_NAME = /^[a-z][a-z0-9-]{0,30}$/;
const ENV_NAME = /^[A-Z_][A-Z0-9_]{0,127}$/;
const SERVICE_HOST = /^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;
/** Environment names the host sets on a service. */
const SERVICE_RESERVED_ENV = new Set(["PORT", "PYLON_APP_URL", "PYLON_APP_HOST"]);
/** Environment names the host also sets on an instance of a service with
 *  `per`. */
const SERVICE_INSTANCE_RESERVED_ENV = new Set(["PYLON_SERVICE_TOKEN", "PYLON_SERVICE_KEY", "PYLON_SERVICE_DATA_DIR"]);
const MAX_SERVICE_INSTANCES = 10_000;

/** Throws when a service has a value the host cannot deploy. */
function validateService(def: ManifestService): void {
  const fail = (msg: string): never => {
    throw new Error(`service(${JSON.stringify(def?.name ?? "")}): ${msg}`);
  };
  if (typeof def?.name !== "string" || !SERVICE_NAME.test(def.name)) {
    fail("name must start with a lowercase letter and hold up to 31 lowercase letters, digits, '-'");
  }
  if (typeof def.dir !== "string" || def.dir === "") fail("dir must be a non-empty path");
  const dir = def.dir.replace(/\\/g, "/");
  if (dir.startsWith("/") || /^[A-Za-z]:/.test(dir) || dir.split("/").includes("..")) {
    fail('dir must be relative to the app root, without ".."');
  }
  if (dir.split("/").every((part) => part === "" || part === ".")) {
    fail("dir must be a directory below the app root");
  }
  const checkCommand = (value: unknown, field: string) => {
    if (typeof value !== "string" || value.trim() === "") fail(`${field} must be a non-empty command`);
    if ((value as string).length > 4000) fail(`${field} must be 4000 characters or fewer`);
    if (/[\0\r]/.test(value as string)) fail(`${field} must not hold a NUL or a carriage return`);
  };
  checkCommand(def.start, "start");
  if (def.setup !== undefined) checkCommand(def.setup, "setup");
  if (def.port !== undefined && (!Number.isInteger(def.port) || def.port < 1024 || def.port > 65535)) {
    fail("port must be an integer from 1024 to 65535");
  }
  if (def.healthPath !== undefined && (typeof def.healthPath !== "string" || !/^\/[\x21-\x7e]{0,255}$/.test(def.healthPath))) {
    fail('healthPath must start with "/"');
  }
  const checkEnvName = (value: unknown, field: string) => {
    if (typeof value !== "string" || !ENV_NAME.test(value)) {
      fail(`${field} must be an environment variable name (A-Z, 0-9, '_')`);
    }
    if (SERVICE_RESERVED_ENV.has(value as string)) fail(`${field} cannot be ${value}: the host sets it`);
    if (def.per !== undefined && SERVICE_INSTANCE_RESERVED_ENV.has(value as string)) {
      fail(`${field} cannot be ${value}: the host sets it`);
    }
  };
  if (def.per !== undefined) {
    if (typeof def.per !== "string" || def.per === "") fail("per must be the name of an entity");
    for (const field of ["urlEnv", "tokenEnv", "keepAwake"] as const) {
      if (def[field] !== undefined) fail(`a service with per cannot have ${field}`);
    }
    if (!Number.isInteger(def.maxInstances) || def.maxInstances! < 1 || def.maxInstances! > MAX_SERVICE_INSTANCES) {
      fail(`a service with per needs maxInstances, an integer from 1 to ${MAX_SERVICE_INSTANCES}`);
    }
    if (
      def.deleteAfterIdleDays !== undefined &&
      (!Number.isInteger(def.deleteAfterIdleDays) || def.deleteAfterIdleDays < 1 || def.deleteAfterIdleDays > 3650)
    ) {
      fail("deleteAfterIdleDays must be an integer from 1 to 3650");
    }
  } else {
    for (const field of ["maxInstances", "deleteAfterIdleDays"] as const) {
      if (def[field] !== undefined) fail(`${field} needs per`);
    }
    checkEnvName(def.urlEnv, "urlEnv");
    if (def.tokenEnv !== undefined) {
      checkEnvName(def.tokenEnv, "tokenEnv");
      if (def.tokenEnv === def.urlEnv) fail("tokenEnv and urlEnv must differ");
    }
  }
  const taken = new Set<string>(def.tokenEnv ? [def.tokenEnv] : []);
  if (def.env !== undefined) {
    if (!Array.isArray(def.env)) fail("env must be a list of secret names");
    for (const name of def.env) {
      checkEnvName(name, "env entries");
      if (taken.has(name)) fail(`${name} is set twice`);
      taken.add(name);
    }
  }
  if (def.vars !== undefined) {
    if (typeof def.vars !== "object" || def.vars === null || Array.isArray(def.vars)) fail("vars must be an object");
    for (const [name, value] of Object.entries(def.vars)) {
      checkEnvName(name, "vars keys");
      if (taken.has(name)) fail(`${name} is set twice`);
      taken.add(name);
      if (typeof value !== "string" || value.length > 4000 || /\0/.test(value)) {
        fail(`vars.${name} must be a string of 4000 characters or fewer`);
      }
    }
  }
  if (def.allowHosts !== undefined) {
    if (!Array.isArray(def.allowHosts) || def.allowHosts.length > 100) fail("allowHosts must be a list of up to 100 hosts");
    for (const host of def.allowHosts) {
      if (typeof host !== "string" || host.length > 253 || !SERVICE_HOST.test(host)) {
        fail(`allowHosts entries must be lowercase hosts such as "api.example.com" or "*.example.com"`);
      }
    }
  }
  if (def.memoryMb !== undefined && (!Number.isInteger(def.memoryMb) || def.memoryMb < 256 || def.memoryMb > 16384)) {
    fail("memoryMb must be an integer from 256 to 16384");
  }
  if (def.keepAwake !== undefined && typeof def.keepAwake !== "boolean") fail("keepAwake must be a boolean");
}

/** One environment variable the app declares it needs. */
export interface ManifestRequiredEnv {
  name: string;
  /** What breaks without it. Printed by `pylon deploy` when it is missing,
   *  so write the consequence, not the category. */
  description: string;
}

/**
 * Declare a recurring job. Runs the named function every time the cron
 * `schedule` matches (the runtime checks once a minute).
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   crons: [
 *     cron("0 * * * *", "hourlyRollup"),     // every hour, on the hour
 *     cron("15 3 * * *", "nightlyCleanup"),   // daily at 03:15
 *   ],
 * });
 * ```
 *
 * `functionName` is a function in `functions/` — make it `internal: true`
 * so it isn't also exposed over HTTP. It runs with anonymous auth, and a
 * function's own `ctx.db.*` calls are server-side (not policy-gated), so a
 * maintenance handler writes directly. Only call
 * `ctx.auth.elevate({ admin: true, reason: "..." })` if it chains an
 * `internal: true` function via `ctx.scheduler`, or you run with
 * `PYLON_STRICT_FN_POLICIES=1`. The `reason` is mandatory (audited).
 *
 * Multiple replicas: each Pylon process runs its own scheduler. On a SHARED
 * datastore (Postgres — the cloud default), the runtime takes a per-minute
 * lease so each cron fires exactly ONCE per tick across all replicas. On
 * per-replica SQLite there's no shared lease, so each replica fires — keep
 * handlers idempotent there (most maintenance work naturally is). A
 * single-machine app always fires exactly once.
 */
export function cron(
  schedule: string,
  functionName: string,
  opts?: { description?: string }
): ManifestCron {
  return {
    schedule,
    function: functionName,
    ...(opts?.description ? { description: opts.description } : {}),
  };
}

/**
 * Declare a self-hosted web font (Google Fonts). At build, Pylon fetches the
 * family, self-hosts the woff2 same-origin, generates `@font-face` + a
 * size-adjusted fallback face, and auto-injects the preload + faces into every
 * SSR page's `<head>` — no render-blocking third-party request, no layout shift.
 *
 * ```ts
 * buildManifest({
 *   // ...
 *   fonts: [
 *     font({ family: "Geist", variable: "--font-sans", weights: ["300..700"], subsets: ["latin"] }),
 *     font({ family: "Geist Mono", variable: "--font-mono", weights: ["400..600"] }),
 *   ],
 * });
 * ```
 *
 * Then use it in CSS: `font-family: var(--font-sans);` (resolves to the family,
 * the zero-CLS fallback, then your `fallback` stack).
 */
export function font(opts: {
  family: string;
  variable: string;
  weights?: string[];
  styles?: ("normal" | "italic")[];
  subsets?: string[];
  display?: "auto" | "block" | "swap" | "fallback" | "optional";
  preload?: boolean;
  fallback?: string[];
  adjustFontFallback?: boolean;
}): ManifestFont {
  return {
    family: opts.family,
    variable: opts.variable,
    weights: opts.weights ?? ["400"],
    styles: opts.styles ?? ["normal"],
    subsets: opts.subsets ?? ["latin"],
    display: opts.display ?? "swap",
    preload: opts.preload ?? true,
    ...(opts.fallback ? { fallback: opts.fallback } : {}),
    adjust_font_fallback: opts.adjustFontFallback ?? true,
  };
}

export function entitiesToManifest(
  entities: EntityDefinition[]
): ManifestEntity[] {
  return entities.map((e) => {
    const result: ManifestEntity = {
      name: e.name,
      fields: Object.entries(e.fields).map(([name, fb]) => {
        const f: ManifestField = {
          name,
          type: fb._def.type,
          optional: fb._def.optional,
          unique: fb._def.unique,
        };
        // Emit optional modifiers only when set — keeps default-shape
        // manifests visually identical to pre-modifier versions in
        // JSON diffs.
        if (fb._def.crdt !== undefined) {
          f.crdt = fb._def.crdt;
        }
        if (fb._def.serverOnly || fb._def.type.startsWith("vector(")) {
          // Vector fields are unconditionally server-only: multi-KB
          // embeddings must never ride the sync stream or HTTP reads.
          f.serverOnly = true;
        }
        if (fb._def.syncOmit) {
          f.syncOmit = true;
        }
        if (fb._def.maxLength !== undefined) {
          f.maxLength = fb._def.maxLength;
        }
        if (fb._def.unsearchable) {
          f.unsearchable = true;
        }
        if (fb._def.readonly) {
          f.readonly = true;
        }
        if (fb._def.encrypted) {
          f.encrypted = true;
        }
        // `default` + `enumValues` are surfaced on the fluent
        // FieldBuilder via the v0.4 SDK. Read off the private
        // backing slot so both APIs serialize identically — apps
        // using the procedural `field` exports get the same
        // ManifestField shape as fluent apps.
        const extra = fb._def;
        if (extra.default) {
          f.default =
            extra.default.kind === "now"
              ? "now"
              : extra.default.kind === "owner"
                ? // Dynamic, auth-derived default. Carried as a sentinel
                  // object the Rust mutation pipeline recognizes; the
                  // storage-layer default-filler skips it (no auth there).
                  ({ $auth: "userId" } satisfies OwnerDefaultSentinel)
                : (extra.default.value as ManifestField["default"]);
        }
        if (extra.enumValues && extra.enumValues.length > 0) {
          f.enumValues = extra.enumValues;
        }
        return f;
      }),
      indexes: (e.indexes ?? []).map((idx) => ({
        name: idx.name,
        fields: idx.fields,
        unique: idx.unique,
        ...(idx.where ? { where: idx.where } : {}),
      })),
    };
    if (e.relations && e.relations.length > 0) {
      result.relations = e.relations.map((r) => ({
        name: r.name,
        target: r.target,
        field: r.field,
        many: r.many,
      }));
    }
    if (e.search) {
      const s = e.search;
      // Only emit the block when at least one list is non-empty — keeps
      // the manifest JSON clean for non-searchable entities.
      const anyDeclared =
        (s.text?.length ?? 0) > 0 ||
        (s.facets?.length ?? 0) > 0 ||
        (s.sortable?.length ?? 0) > 0;
      if (anyDeclared) {
        result.search = {
          text: s.text ?? [],
          facets: s.facets ?? [],
          sortable: s.sortable ?? [],
        };
      }
    }
    // Emit only when opted OUT — the runtime defaults sync to true.
    if (e.sync === false) {
      result.sync = false;
    } else if (e.sync && typeof e.sync === "object") {
      // A SCOPE. Flattened into sibling keys rather than nested under `sync`
      // so the field keeps its boolean shape on the wire: an older binary
      // reading this manifest still sees `sync: true` and replicates
      // everything — more data than intended, which is the right way for
      // this to degrade. Nesting would make `sync` fail to deserialize as a
      // bool and take the whole app down on a version skew.
      const scope = e.sync;
      if (scope.where !== undefined) result.sync_scope = scope.where;
      if (scope.limit !== undefined) result.sync_limit = scope.limit;
    }
    // Emit only when opted OUT — the runtime defaults crdt to true.
    if (e.crdt === false) {
      result.crdt = false;
    }
    if (e.audit === true) {
      result.audit = true;
    }
    if (e.retention) {
      result.retention = {
        field: e.retention.field,
        ...(e.retention.after ? { after: e.retention.after } : {}),
        ...(e.retention.hold ? { hold: e.retention.hold } : {}),
      };
    }
    if (e.afterEdit) {
      const delay = e.afterEdit.delaySeconds ?? 5;
      if (!e.afterEdit.fn) throw new Error(`${e.name}: afterEdit needs fn`);
      if (!Number.isInteger(delay) || delay < 1) {
        throw new Error(`${e.name}: afterEdit.delaySeconds must be a whole number of seconds, at least 1`);
      }
      result.after_edit = { function: e.afterEdit.fn, delay_secs: delay };
    }
    return result;
  });
}

export function routesToManifest(routes: RouteDefinition[]): ManifestRoute[] {
  return routes.map((r) => {
    const result: ManifestRoute = { path: r.path, mode: r.mode };
    if (r.query) result.query = r.query;
    if (r.auth) result.auth = r.auth;
    if (r.component) result.component = r.component;
    if (r.layouts && r.layouts.length > 0) result.layouts = r.layouts;
    if (r.kind && r.kind !== "page") result.kind = r.kind;
    return result;
  });
}

/**
 * Walk the project's `app/` directory and discover file-based SSR
 * routes. Returns `RouteDefinition[]` ready to slot into
 * `buildManifest({ routes })`.
 *
 * Mapping (Next App Router-shaped):
 *   - `app/page.tsx` → `/`
 *   - `app/about/page.tsx` → `/about`
 *   - `app/blog/[slug]/page.tsx` → `/blog/:slug`
 *   - `app/layout.tsx` wraps every page below
 *   - `app/(marketing)/about/page.tsx` → `/about` (group strip)
 *
 * Sorts deterministically — literal segments before parameterized
 * ones at each depth — so the Rust matcher's first-match-wins
 * lookup picks the right route.
 *
 * `not-found.tsx` / `error.tsx` boundaries are emitted as `kind`-tagged
 * routes here; `loading.tsx` is resolved at render time by the SSR runtime
 * (filesystem walk), so it needs no discovery entry.
 */
export async function discoverAppRoutes(opts?: {
  appDir?: string;
}): Promise<RouteDefinition[]> {
  // Pull node fs/path lazily. @pylonsync/sdk has no @types/node dep
  // (kept light so client bundles stay tiny), so we type as `any`
  // and validate at runtime — users call this from app.ts under
  // Bun/Node, where the requires resolve.
  //
  // ESM Bun/Node doesn't expose `require` on globalThis. Build one
  // via createRequire(import.meta.url) — the standard ESM →
  // node-builtins escape hatch. The optional-chain on `require`
  // covers the browser case (returns undefined, we fall through to
  // []).
  let fs: any;
  let path: any;
  try {
    const nodeReq = (globalThis as any).require ??
      (await import("node:module")).createRequire(import.meta.url);
    fs = nodeReq("node:fs");
    path = nodeReq("node:path");
  } catch {
    // Browser bundle hit — there's no `app/` to discover. Returning
    // [] keeps the function safe to import from client code too.
    return [];
  }
  if (!fs || !path) return [];

  const cwd = (globalThis as any).process?.cwd?.() ?? ".";
  const appDir =
    opts?.appDir && path.isAbsolute(opts.appDir)
      ? opts.appDir
      : path.join(cwd, opts?.appDir ?? "app");
  if (!fs.existsSync(appDir) || !fs.statSync(appDir).isDirectory()) {
    return [];
  }

  type PageHit = {
    segments: string[];
    component: string;
    layouts: string[];
  };
  type BoundaryHit = {
    segments: string[];
    component: string;
    layouts: string[];
    kind: "not-found" | "error";
  };
  type RouteHandlerHit = { segments: string[]; component: string };
  const pages: PageHit[] = [];
  const boundaries: BoundaryHit[] = [];
  const routeHandlers: RouteHandlerHit[] = [];
  // `opengraph-image.{tsx,ts,jsx,js}` colocated with any segment. Each
  // default-exports a function returning an `ImageResponse` (or React
  // element); the SSR runtime renders it to a PNG on demand and pages under
  // the segment get an auto `og:image` meta tag pointing at it.
  const ogImages: RouteHandlerHit[] = [];

  // Resolve the first existing `<base>.{tsx,ts,jsx,js}` in `dir` and
  // return it as a cwd-relative, extension-less module path (or null).
  // Component paths always use "/", on Windows too: they are manifest keys,
  // client-bundle import specifiers, and the input to the SSR runtime's
  // boundary walk, all of which split on "/".
  const findModule = (dir: string, base: string): string | null => {
    const hit = [`${base}.tsx`, `${base}.ts`, `${base}.jsx`, `${base}.js`]
      .map((n: string) => path.join(dir, n))
      .find((p: string) => fs.existsSync(p));
    return hit
      ? path
          .relative(cwd, hit)
          .replace(/\.(tsx?|jsx?)$/, "")
          .replace(/\\/g, "/")
      : null;
  };

  function walk(dir: string, segments: string[], layouts: string[]): void {
    let entries: Array<{ name: string; isDirectory(): boolean }>;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    const layoutHere = findModule(dir, "layout");
    const nextLayouts = layoutHere ? [...layouts, layoutHere] : layouts;
    const pageHere = findModule(dir, "page");
    if (pageHere) {
      pages.push({
        segments: [...segments],
        component: pageHere,
        layouts: nextLayouts,
      });
    }
    // Boundary modules (not-found.tsx / error.tsx) co-located with a
    // segment. They wrap in the layouts ABOVE them (nextLayouts) so the
    // root not-found renders inside the root shell. The host consults
    // these for unmatched-URL 404s + render-failure 500s.
    const notFoundHere = findModule(dir, "not-found");
    if (notFoundHere) {
      boundaries.push({
        segments: [...segments],
        component: notFoundHere,
        layouts: nextLayouts,
        kind: "not-found",
      });
    }
    const errorHere = findModule(dir, "error");
    if (errorHere) {
      boundaries.push({
        segments: [...segments],
        component: errorHere,
        layouts: nextLayouts,
        kind: "error",
      });
    }
    // Form/method handler (`route.ts` exporting POST/PUT/PATCH/DELETE). Matched
    // on its path for non-GET requests only — never rendered, no layouts.
    const routeHere = findModule(dir, "route");
    if (routeHere) {
      routeHandlers.push({ segments: [...segments], component: routeHere });
    }
    // Dynamic OG image colocated with this segment. Rendered to PNG on
    // demand; never navigable/hydrated.
    const ogImageHere = findModule(dir, "opengraph-image");
    if (ogImageHere) {
      ogImages.push({ segments: [...segments], component: ogImageHere });
    }
    for (const e of entries) {
      if (!e.isDirectory()) continue;
      if (e.name.startsWith(".") || e.name === "node_modules") continue;
      const sub = path.join(dir, e.name);
      const isGroup = e.name.startsWith("(") && e.name.endsWith(")");
      const newSegments = isGroup ? segments : [...segments, e.name];
      walk(sub, newSegments, nextLayouts);
    }
  }
  walk(appDir, [], []);

  // Segment kinds, least-to-most greedy:
  //   static            "blog"          rank 0  (most specific)
  //   dynamic param     "[slug]"        rank 1  → :slug
  //   catch-all         "[...slug]"     rank 2  → *slug   (matches ≥1 segment)
  //   optional catch-all"[[...slug]]"   rank 3  → *?slug  (matches ≥0 segments)
  // A catch-all is only valid as the LAST segment of a route (it consumes
  // the rest of the path); Next.js enforces the same.
  const isOptionalCatchAll = (s: string): boolean =>
    s.startsWith("[[...") && s.endsWith("]]");
  const isCatchAll = (s: string): boolean =>
    s.startsWith("[...") && s.endsWith("]") && !isOptionalCatchAll(s);
  const isParam = (s: string): boolean =>
    s.startsWith("[") && s.endsWith("]") && !isCatchAll(s) && !isOptionalCatchAll(s);
  const segRank = (s: string): number =>
    isOptionalCatchAll(s) ? 3 : isCatchAll(s) ? 2 : isParam(s) ? 1 : 0;
  pages.sort((a, b) => {
    const minLen = Math.min(a.segments.length, b.segments.length);
    for (let i = 0; i < minLen; i++) {
      const ar = segRank(a.segments[i]);
      const br = segRank(b.segments[i]);
      if (ar !== br) return ar - br; // more specific (lower rank) first
      if (a.segments[i] !== b.segments[i]) {
        return a.segments[i] < b.segments[i] ? -1 : 1;
      }
    }
    return a.segments.length - b.segments.length;
  });

  // Convert a discovered file segment to its route-pattern token. The Rust
  // matcher (frontend.rs `match_ssr_route`) reads these markers back:
  //   :name   dynamic param      *name   catch-all      *?name  optional catch-all
  const segmentToToken = (s: string): string => {
    if (isOptionalCatchAll(s)) return `*?${s.slice(5, -2)}`; // [[...x]] → *?x
    if (isCatchAll(s)) return `*${s.slice(4, -1)}`; //          [...x]   → *x
    if (isParam(s)) return `:${s.slice(1, -1)}`; //             [x]      → :x
    return s;
  };
  const segmentsToPath = (segments: string[]): string =>
    "/" + segments.map(segmentToToken).join("/");

  const pageRoutes: RouteDefinition[] = pages.map((p) => ({
    path: segmentsToPath(p.segments),
    mode: "ssr" as const,
    component: p.component,
    layouts: p.layouts,
  }));

  // Boundary routes carry `kind` and the segment-prefix path. The host
  // never matches them as navigable URLs; it picks the longest-prefix
  // not-found for an unmatched URL. Sorted deepest-first so prefix
  // selection is stable.
  const boundaryRoutes: RouteDefinition[] = boundaries
    .sort((a, b) => b.segments.length - a.segments.length)
    .map((b) => ({
      path: segmentsToPath(b.segments),
      mode: "ssr" as const,
      component: b.component,
      layouts: b.layouts,
      kind: b.kind,
    }));

  // Form/method handlers. Keyed by the SAME path token form as pages
  // (`:param` / `*catch-all`), matched by the host for non-GET methods only.
  const routeRoutes: RouteDefinition[] = routeHandlers.map((r) => ({
    path: segmentsToPath(r.segments),
    mode: "ssr" as const,
    component: r.component,
    kind: "route" as const,
  }));

  // Root-level data conventions (Next-style): `app/sitemap.{ts,tsx,js,jsx}` →
  // `/sitemap.xml`, `app/robots.{...}` → `/robots.txt`. Each exports a default
  // (optionally async) function returning sitemap entries / a robots object;
  // the SSR runtime detects these by component basename, calls the export, and
  // serializes the return to XML / plain text (no React render). Root-level
  // only for now (no route-group nesting / `generateSitemaps` id sharding).
  const dataRoutes: RouteDefinition[] = [];
  const sitemapMod = findModule(appDir, "sitemap");
  if (sitemapMod) {
    dataRoutes.push({
      path: "/sitemap.xml",
      mode: "ssr",
      component: sitemapMod,
      kind: "sitemap",
    });
  }
  const robotsMod = findModule(appDir, "robots");
  if (robotsMod) {
    dataRoutes.push({
      path: "/robots.txt",
      mode: "ssr",
      component: robotsMod,
      kind: "robots",
    });
  }
  // `app/llms.ts` → `/llms.txt` (llmstxt.org). Same shape as sitemap/robots:
  // a default export returning structured data, serialized by the SSR runtime.
  // It is the file an agent reads FIRST to decide whether this site is worth
  // its context, so it earns a convention rather than a hand-written route.
  const llmsMod = findModule(appDir, "llms");
  if (llmsMod) {
    dataRoutes.push({
      path: "/llms.txt",
      mode: "ssr",
      component: llmsMod,
      kind: "llms",
    });
  }

  // Dynamic OG image routes: `<segment>/opengraph-image` (root → just
  // `/opengraph-image`). Matched like a page (params flow through) but
  // served as a PNG by the SSR runtime — never rendered as HTML or hydrated.
  const ogImageRoutes: RouteDefinition[] = ogImages.map((o) => ({
    path:
      o.segments.length === 0
        ? "/opengraph-image"
        : `${segmentsToPath(o.segments)}/opengraph-image`,
    mode: "ssr" as const,
    component: o.component,
    kind: "og-image" as const,
  }));

  // Every navigable route — pages, method handlers, sitemap/robots, dynamic
  // OG images — shares one first-match-wins table in the Rust matcher, so
  // they must ALL sort literal-before-parameterized together. Appending the
  // special kinds after pages let a top-level dynamic page shadow its
  // literal siblings: with `app/[orgSlug]/page.tsx` in the table first,
  // GET /opengraph-image (and /sitemap.xml, /robots.txt) matched `/:orgSlug`
  // and rendered the page's 404 instead of the special route. Boundaries are
  // excluded — they're picked by longest-prefix, not table order.
  const tokenRank = (s: string): number =>
    s.startsWith("*?") ? 3 : s.startsWith("*") ? 2 : s.startsWith(":") ? 1 : 0;
  const navigable = [
    ...pageRoutes,
    ...routeRoutes,
    ...dataRoutes,
    ...ogImageRoutes,
  ].sort((a, b) => {
    const as = a.path.split("/").filter(Boolean);
    const bs = b.path.split("/").filter(Boolean);
    const minLen = Math.min(as.length, bs.length);
    for (let i = 0; i < minLen; i++) {
      const ar = tokenRank(as[i]);
      const br = tokenRank(bs[i]);
      if (ar !== br) return ar - br; // more specific (lower rank) first
      if (as[i] !== bs[i]) return as[i] < bs[i] ? -1 : 1;
    }
    return as.length - bs.length;
  });

  return [...navigable, ...boundaryRoutes];
}

// ---------------------------------------------------------------------------
// Function discovery
// ---------------------------------------------------------------------------

/**
 * A function definition as `@pylonsync/functions` builds it. Structural —
 * the SDK does not depend on that package (it would drag server-only
 * modules into client bundles), so this mirrors the shape the runtime
 * loader checks for.
 */
interface RuntimeFnDefinition {
  type: "query" | "mutation" | "action";
  handler: unknown;
  args?: Record<string, RuntimeValidator>;
  internal?: boolean;
  auth?: string;
}

/** A `v.*` validator: `{type, optional?, table?, items?, variants?}`. */
interface RuntimeValidator {
  type: string;
  optional?: boolean;
  table?: string;
  variants?: RuntimeValidator[];
}

/**
 * Map a validator onto the manifest's field type.
 *
 * `FieldType` has no array or union variant, so `v.array(...)`,
 * `v.union(...)`, and `v.any()` all land on `json`. The element type in
 * `Validator.items` is information this boundary throws away — widening
 * `FieldType` is the fix, and it would materially improve a generated
 * OpenAPI spec. `argsToInput` maps `v.union(T, v.null())` to T with
 * `nullable: true` before it calls this, and marks any other validator that
 * accepts null (see `acceptsNull`).
 */
function validatorToFieldType(validator: RuntimeValidator): FieldType {
  switch (validator.type) {
    case "string":
      return "string";
    case "int":
      return "int";
    case "float":
    case "number":
      return "float";
    case "bool":
    case "boolean":
      return "bool";
    case "datetime":
      return "datetime";
    case "id":
      // `v.optional(v.id("Event"))` spreads the inner validator, so
      // `table` survives the optional wrapper.
      return validator.table ? (`id(${validator.table})` as FieldType) : "string";
    default:
      return "json";
  }
}

function argsToInput(
  args: Record<string, RuntimeValidator> | undefined
): InputFieldDefinition[] {
  if (!args) return [];
  return Object.entries(args).map(([name, validator]) => {
    const inner = nullableInner(validator);
    return {
      name,
      type: validatorToFieldType(inner ?? validator),
      // `v.optional(inner)` sets `optional: true` on the spread validator
      // itself, so this reads correctly without unwrapping.
      optional: validator.optional === true,
      ...(inner || acceptsNull(validator) ? { nullable: true } : {}),
    };
  });
}

/**
 * True when the validator accepts `null`. The same rule as `acceptsNull` in
 * @pylonsync/functions' validateArgs, which the router's /api/actions check
 * follows through the manifest's `nullable` flag.
 */
function acceptsNull(validator: RuntimeValidator): boolean {
  switch (validator.type) {
    case "null":
    case "any":
    case "json":
      return true;
    case "union":
      return (validator.variants ?? []).some(acceptsNull);
    default:
      return false;
  }
}

/**
 * The T in `v.union(T, v.null())`: a union with one or more `v.null()`
 * variants and exactly one other variant. Any other validator returns
 * `undefined`.
 */
function nullableInner(validator: RuntimeValidator): RuntimeValidator | undefined {
  if (validator.type !== "union" || !validator.variants) return undefined;
  const values = validator.variants.filter((variant) => variant.type !== "null");
  if (values.length !== 1 || values.length === validator.variants.length) return undefined;
  return values[0];
}

export interface DiscoveredFunctions {
  queries: QueryDefinition[];
  actions: ActionDefinition[];
  /** True when any discovered function is an `agent()` — buildManifest
   *  then injects the AgentRun/AgentMessage entities + policies. */
  hasAgents?: boolean;
}

/**
 * Walk `functions/` and return every externally callable function, for
 * `buildManifest({ queries, actions })`.
 *
 * The counterpart to `discoverAppRoutes()`. Without it, `buildManifest`
 * takes `queries`/`actions` that nothing produces, so apps ship
 * manifests describing zero callable endpoints while `/api/fn/<name>`
 * serves dozens — `/api/manifest`, the generated OpenAPI spec, and
 * `pylon codegen` all under-report in the same silent way.
 *
 * Discovery deliberately mirrors the runtime loader
 * (`packages/functions/src/runtime.ts`) exactly: top-level `.ts`/`.js`
 * files in `functions/`, no recursion, name = basename without the
 * extension, and a default export whose `type` is a string and whose
 * `handler` is a function. Anything the runtime would not register does
 * not appear here, and vice versa — a manifest that disagrees with the
 * router describes endpoints that don't exist.
 *
 * `internal: true` functions are excluded: the router refuses external
 * calls to them with `FN_NOT_FOUND`, so listing them would document
 * endpoints no client can reach.
 *
 * Queries go to `queries`; mutations and actions both go to `actions`,
 * because the manifest's split is read vs write and has no third bucket.
 * `fnType` on the entry preserves which one it was.
 *
 * Each file is dynamically imported, so function modules must be free of
 * side effects at import time. That is already true of any module the
 * runtime loads — this runs the same imports the server does — but it is
 * a contract worth knowing about.
 */
export async function discoverFunctions(opts?: {
  fnDir?: string;
}): Promise<DiscoveredFunctions> {
  // Same lazy node-builtin resolution as discoverAppRoutes: the SDK
  // carries no @types/node and must stay importable from client code.
  let fs: any;
  let path: any;
  let url: any;
  try {
    const nodeReq =
      (globalThis as any).require ??
      (await import("node:module")).createRequire(import.meta.url);
    fs = nodeReq("node:fs");
    path = nodeReq("node:path");
    url = nodeReq("node:url");
  } catch {
    return { queries: [], actions: [] };
  }
  if (!fs || !path || !url) return { queries: [], actions: [] };

  const cwd = (globalThis as any).process?.cwd?.() ?? ".";
  const fnDir =
    opts?.fnDir && path.isAbsolute(opts.fnDir)
      ? opts.fnDir
      : path.join(cwd, opts?.fnDir ?? "functions");
  if (!fs.existsSync(fnDir) || !fs.statSync(fnDir).isDirectory()) {
    return { queries: [], actions: [] };
  }

  const files: string[] = fs
    .readdirSync(fnDir)
    .filter((f: string) => f.endsWith(".ts") || f.endsWith(".js"))
    // Sorted so two machines produce byte-identical manifests.
    .sort();

  const queries: QueryDefinition[] = [];
  const actions: ActionDefinition[] = [];
  let hasAgents = false;

  for (const file of files) {
    const name = file.replace(/\.(ts|js)$/, "");
    let definition: RuntimeFnDefinition | undefined;
    try {
      const mod = await import(
        url.pathToFileURL(path.join(fnDir, file)).href
      );
      definition = mod?.default as RuntimeFnDefinition | undefined;
    } catch {
      // A module that won't import can't be serving traffic either.
      // The runtime loader logs and skips; so do we, rather than
      // failing the whole manifest build over one bad file.
      continue;
    }

    // The runtime's own registration check. A default export that isn't
    // a function definition (a config object, a React component in the
    // wrong directory) is silently skipped there and here.
    const shape = definition as unknown as Record<string, unknown> | undefined;
    if (
      !shape ||
      typeof shape.type !== "string" ||
      typeof shape.handler !== "function"
    ) {
      continue;
    }
    if (shape.internal === true) continue;
    const isAgent = shape.__pylonAgent === true;
    if (isAgent) hasAgents = true;

    const input = argsToInput(definition!.args);
    const auth = typeof shape.auth === "string" ? shape.auth : undefined;
    if (definition!.type === "query") {
      queries.push({ name, input, auth });
    } else {
      actions.push({
        name,
        input,
        auth,
        fnType: definition!.type,
        ...(isAgent ? { isAgent: true } : {}),
      });
    }
  }

  return { queries, actions, hasAgents };
}

function inputFieldToManifest(f: InputFieldDefinition): ManifestInputField {
  return {
    name: f.name,
    type: f.type,
    optional: f.optional ?? false,
    unique: false as const,
    ...(f.nullable ? { nullable: true } : {}),
  };
}

export function queriesToManifest(queries: QueryDefinition[]): ManifestQuery[] {
  return queries.map((q) => {
    const result: ManifestQuery = { name: q.name };
    if (q.input && q.input.length > 0) {
      result.input = q.input.map(inputFieldToManifest);
    }
    if (q.auth) result.auth = q.auth;
    return result;
  });
}

export function actionsToManifest(
  actions: ActionDefinition[]
): ManifestAction[] {
  return actions.map((a) => {
    const result: ManifestAction = { name: a.name };
    if (a.input && a.input.length > 0) {
      result.input = a.input.map(inputFieldToManifest);
      result.nullableInputs = true;
    }
    if (a.auth) result.auth = a.auth;
    if (a.fnType) result.fn_type = a.fnType;
    return result;
  });
}

export function policiesToManifest(
  policies: PolicyDefinition[]
): ManifestPolicy[] {
  return policies.map((p, i) => {
    const result: ManifestPolicy = {
      // Final-resort name autogen. `buildManifest` upstream already
      // names every attached-via-fluent policy, but a caller passing
      // `policies: [policy({ allowRead: "..." })]` to a custom
      // manifest builder would slip through with `name: undefined`.
      // Stamp a unique fallback so the runtime never sees a blank.
      name:
        p.name && p.name.length > 0
          ? p.name
          : `${(p.entity ?? p.action ?? "unnamed").toLowerCase()}_p${i}`,
    };
    if (p.allow) result.allow = p.allow;
    if (p.allowRead) result.allowRead = p.allowRead;
    if (p.allowInsert) result.allowInsert = p.allowInsert;
    if (p.allowUpdate) result.allowUpdate = p.allowUpdate;
    if (p.allowDelete) result.allowDelete = p.allowDelete;
    if (p.allowWrite) result.allowWrite = p.allowWrite;
    if (p.entity) result.entity = p.entity;
    if (p.action) result.action = p.action;
    return result;
  });
}

/**
 * Auth configuration block for the manifest. Mirrors better-auth's
 * `betterAuth({ user, session, trustedOrigins })` shape.
 *
 * All fields optional with sensible defaults — apps that don't pass
 * an `auth({...})` block to `buildManifest` get the framework defaults
 * (User entity named "User", strip `passwordHash`, 30-day sessions,
 * no cookie cache, trusted origins from `PYLON_TRUSTED_ORIGINS` env).
 *
 * `trustedOrigins` is the unified source for **all three gates** —
 * CORS, CSRF, and OAuth-redirect. Loopback origins
 * (`http://localhost`, `127.0.0.1`, `[::1]`, any port) are always
 * auto-trusted across all three gates so `pylon dev` works without
 * any allowlist config.
 *
 * @example
 * auth({
 *   user: {
 *     entity: "User",
 *     expose: ["id", "email", "displayName"],
 *     hide: ["passwordHash", "internalNotes"],
 *   },
 *   session: { expiresIn: 60 * 60 * 24 * 7 }, // 7 days
 *   trustedOrigins: ["https://app.example.com"],
 * })
 */
export type AuthConfig = {
  /**
   * Additional organization role slugs. Built-ins (`owner`, `admin`,
   * `member`) remain available. Custom roles are exact-match labels and do
   * not inherit member/admin permissions.
   */
  orgRoles?: string[];
  user?: {
    /** Manifest entity name pylon treats as the User table. Default `"User"`. */
    entity?: string;
    /** Allowlist of fields exposed via `/api/auth/session`. Empty = all (minus hide list). */
    expose?: string[];
    /** Additional fields stripped (combined with default `passwordHash` + `_*`). */
    hide?: string[];
    /**
     * Field on the User row that, when truthy, lifts the session's
     * `auth.is_admin = true`. Examples: `"isAdmin"` (bool column),
     * `"role"` (string equal to "admin"), `"roles"` (array containing
     * "admin"). Default unset — only `PYLON_ADMIN_TOKEN` grants admin.
     *
     * Set this when you want platform admins to sign in with their
     * regular account (Studio gates on `is_admin`, dashboards can
     * branch on it, etc.). The env-token path keeps working as the
     * bootstrap / CI escape hatch.
     */
    adminField?: string;
  };
  session?: {
    /** New session lifetime in seconds. Default 30 days. */
    expiresIn?: number;
    /** Cookie cache config — bake claims into the cookie so reads avoid the DB. */
    cookieCache?: {
      enabled?: boolean;
      /** Max staleness in seconds. Default 5 minutes. */
      maxAge?: number;
      /** Auth-context fields baked into the cookie envelope (always includes `user_id`). */
      claims?: string[];
    };
  };
  /**
   * Org / OrgMember / OrgInvite entity configuration. Apps that use
   * the framework's `/api/auth/orgs/*` surface declare these entities
   * in their schema with the framework's required fields. Add custom
   * fields freely (logo, industry, billingEmail, etc.) — the framework
   * reads / writes only the fields it manages.
   *
   * Defaults to entities named `Org`, `OrgMember`, `OrgInvite`. Rename
   * via the three string fields if your codebase uses different names
   * (e.g. `Organization` / `Membership`). Set `disabled: true` to opt
   * out of the framework's routes entirely — useful when the app has
   * its own org flow in TS and doesn't want the framework's parallel
   * write paths.
   */
  org?: {
    /** Entity name for the org table. Default `"Org"`. */
    entity?: string;
    /** Entity name for membership rows. Default `"OrgMember"`. */
    memberEntity?: string;
    /** Entity name for invite rows. Default `"OrgInvite"`. */
    inviteEntity?: string;
    /**
     * Disable the framework's `/api/auth/orgs/*` routes. Endpoints
     * return `501 ORG_NOT_CONFIGURED`. Use when you implement org
     * management entirely in your own TypeScript functions.
     */
    disabled?: boolean;
    /**
     * Mirror org memberships from an upstream Pylon identity provider.
     * On every login through `provider`, the IdP's `orgs` claim
     * (`[{ id, name, slug?, role }]`) is reconciled against local Org
     * rows keyed by `externalIdField`: orgs are created and joined,
     * roles updated, and (with `removeMissing`) memberships absent from
     * the claim removed. Each login also writes the claim's name (and,
     * with `slugField`, its slug) onto the mirror. The org entity must
     * declare `externalIdField` (and `slugField`) as
     * `field.string().optional().unique()`.
     *
     * Memberships refresh from the IdP on sign-in, and at most every 5
     * minutes while the user is signed in (triggered by
     * `GET /api/auth/me`). `POST /api/auth/orgs/refresh` refreshes them
     * at once, at most every 10 seconds per user.
     */
    federation?: {
      /** OAuth provider id whose `orgs` claim is trusted, e.g. `"stack0"`. */
      provider: string;
      /** Field on the org entity holding the upstream org id. Default `"externalId"`. */
      externalIdField?: string;
      /** Drop mirrored memberships absent from the claim. Default `true`. */
      removeMissing?: boolean;
      /** Claim role → local role. Unknown roles fall back to `member`. */
      roleMap?: Record<string, string>;
      /** Refuse `POST /api/auth/orgs` with `403 ORG_FEDERATED`. Default `true`. */
      disableLocalCreate?: boolean;
      /**
       * Field on the org entity that receives the claim's `slug`, for
       * org-scoped URLs like `/dashboard/orgs/<slug>`. Unset: not mirrored.
       */
      slugField?: string;
    };
  };
  /**
   * Per-app trusted origins. Single declarative source for the three
   * browser-facing gates: CORS, CSRF, OAuth `?callback=` validation.
   * Merged with `PYLON_TRUSTED_ORIGINS` (OAuth) / `PYLON_CORS_ORIGIN`
   * (CORS) / `PYLON_CSRF_ORIGINS` (CSRF) env vars when ops need to
   * split per-gate. Loopback (`http://localhost`, `127.0.0.1`, `[::1]`,
   * any port) is always auto-trusted at every gate.
   */
  trustedOrigins?: string[];
  /**
   * Name of a function the runtime calls before it deletes a user through
   * `DELETE /api/auth/account`. Pylon deletes the User row and its own
   * auth-side rows (sessions, API keys, linked accounts, trusted devices).
   * It does not know which app tables belong to the user, so the named
   * function must remove them. It runs as the user with `{ userId }`; a
   * failure aborts the deletion and the client gets
   * `ACCOUNT_DELETE_HOOK_FAILED`. Required by the App Store's account
   * deletion rule whenever an app stores user content.
   */
  onDeleteAccount?: string;
  /**
   * Limit who may create an account, for an app that only a team uses.
   * Omit it to let anyone sign up.
   *
   * When it is set, a new account is created only for an email that:
   *
   * - matches an `allow` entry (`"ada@example.com"`, or `"@example.com"`
   *   for every address at that domain),
   * - has a row in the `invites` entity whose `email` is that address in
   *   lowercase, or
   * - has a pending org invite.
   *
   * The person must also prove they own the email: an email code or link,
   * an OAuth or SSO provider that marks the email verified, or the code
   * that a password sign-up sends (the client repeats
   * `/api/auth/password/register` with `code`). Phone and wallet sign-ups
   * cannot create accounts. Guest sessions are refused, so
   * `auth.userId != null` means a signed-in member. Existing accounts sign
   * in as before.
   *
   * ```ts
   * auth({ signup: { allow: ["@acme.com"], invites: "Invite" } })
   * ```
   */
  signup?: {
    /** Emails and `@domain` entries that may create an account. */
    allow?: string[];
    /**
     * Entity whose rows invite an email to sign up. It must declare
     * `email: field.string()`; store the email in lowercase. Your
     * policies decide who may write it.
     */
    invites?: string;
  };
};

// ---------------------------------------------------------------------------
// LLM provider configuration
// ---------------------------------------------------------------------------

/**
 * Developer-facing camelCase config consumed by the `llm({...})`
 * factory. All fields optional. The provider configured from env
 * (`PYLON_LLM_PROVIDER` with `ANTHROPIC_API_KEY` or `OPENAI_API_KEY`)
 * serves every model that no entry in `providers` lists.
 */
export type LlmConfig = {
  /** Provider name. Default: env detection. */
  provider?: "anthropic" | "openai";
  /**
   * Model used when a `ctx.llm` call doesn't pass its own `model`.
   * There is no built-in fallback — declare it here or pass `model`
   * at each call site. A hardcoded default would go stale the moment
   * the provider ships a new generation.
   */
  defaultModel?: string;
  /**
   * Allowlist of models callers may request via the `model` field.
   * Empty = no extra allowance beyond what `PYLON_AI_MODELS_ALLOWED`
   * env provides. Non-admin callers can't request models outside
   * this list.
   */
  allowedModels?: string[];
  /**
   * More providers, by name. A `ctx.llm` call whose model one of them
   * lists goes to that provider. Any provider that speaks the Anthropic
   * Messages API or the OpenAI Chat Completions API works without a new
   * Pylon release.
   *
   * ```ts
   * providers: {
   *   gemini: {
   *     protocol: "openai",
   *     baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
   *     apiKeyEnv: "GEMINI_API_KEY",
   *     models: ["gemini-4-neon"],
   *   },
   * }
   * ```
   */
  providers?: Record<string, LlmProviderConfig>;
};

/** One provider declared in `llm({ providers })`. */
export type LlmProviderConfig = {
  /** The API the endpoint speaks. */
  protocol: "anthropic" | "openai";
  /**
   * URL prefix that includes the API version, as in the provider SDKs'
   * own `baseUrl`. Pylon appends `/chat/completions` (openai) or
   * `/messages` (anthropic). HTTPS is required, except for localhost.
   */
  baseUrl: string;
  /**
   * Name of the env var that holds the API key. The key stays out of code.
   * Names that start with `PYLON_` or `STACK0_`, and `DATABASE_URL`, are
   * refused. With `PYLON_LLM_KEY_ENVS` set, the name must be in that list.
   */
  apiKeyEnv: string;
  /** Exact model names this provider serves. */
  models: string[];
};

export type ManifestLlmConfig = {
  provider?: "anthropic" | "openai";
  default_model?: string;
  allowed_models?: string[];
  providers?: ManifestLlmProvider[];
};

export type ManifestLlmProvider = {
  name: string;
  protocol: "anthropic" | "openai";
  base_url: string;
  api_key_env: string;
  models: string[];
};

// ---------------------------------------------------------------------------
// Connection (per-user OAuth integrations)
// ---------------------------------------------------------------------------

/**
 * Developer-facing config for `defineConnection({...})`. Each entry
 * adds a `ctx.connections.<name>` surface to mutation + action ctx
 * (server-side tokens and keys, never visible to the browser).
 *
 * `provider` selects the provider: a sign-in provider from pylon-auth's
 * built-in list (`google`, `github`, `slack`, `microsoft`, etc.) or a
 * business integration (`square`, `stripe`, `clover`, `calendly`,
 * `mailchimp`). `name` is the app-facing key — different connections
 * can target the same provider with different scopes
 * (e.g. `google-calendar` vs `google-drive`).
 *
 * `owner: "app"` makes one connection for the whole app — the
 * business's own Square or Stripe account — that any server function
 * reads (including for an anonymous visitor) and only an admin changes.
 * The default `owner: "user"` links each signed-in user's own account.
 *
 * `kind: "api_key"` stores key fields instead of running OAuth (Toast's
 * Standard API access, a Stripe restricted key). `fields` names them;
 * the default is the provider's own list (`stripe`: `secretKey`,
 * `square`: `accessToken`, `toast`: `clientId`, `clientSecret`,
 * `restaurantGuid`), else `apiKey`.
 *
 * Configuration: per-provider client id + secret come from env
 * (`PYLON_OAUTH_<PROVIDER>_CLIENT_ID`, `PYLON_OAUTH_<PROVIDER>_CLIENT_SECRET`).
 * Callback URL is derived from `PYLON_PUBLIC_URL` +
 * `/api/connections/<name>/callback`. On a platform that brokers
 * connections (`PYLON_CONNECTIONS_BROKER_URL`), the platform runs the
 * OAuth flow for app connections and the app needs no client secret.
 *
 * Storage: the framework auto-creates a `_Connection` entity at
 * boot when any connection is declared; token and key fields are AEAD-
 * encrypted at rest (`PYLON_ENCRYPTION_KEY` is REQUIRED — boot
 * fails without it when connections are declared).
 */
export type ConnectionConfig = {
  /** App-facing key. `ctx.connections.get(name)` matches on this. */
  name: string;
  /** Provider identifier: a pylon-auth OAuth provider or an integration. */
  provider: string;
  /** Whitespace-separated scopes. Empty = provider default. */
  scopes?: string;
  /** `"user"` (default) or `"app"`. */
  owner?: "user" | "app";
  /** `"oauth"` (default) or `"api_key"`. */
  kind?: "oauth" | "api_key";
  /** API-key field names, for `kind: "api_key"`. */
  fields?: string[];
};

export type ManifestConnection = {
  name: string;
  provider: string;
  scopes?: string;
  owner?: "user" | "app";
  kind?: "oauth" | "api_key";
  fields?: string[];
};

/**
 * Declare a server-side integration. Returns the manifest entry the
 * runtime parses. Re-exported through `app.ts`:
 *
 * ```ts
 * import { defineConnection } from "@pylonsync/sdk";
 *
 * export const googleConn = defineConnection({
 *   name: "google",
 *   provider: "google",
 *   scopes: "email profile https://www.googleapis.com/auth/calendar.readonly",
 * });
 *
 * // The business's Square account, used by the store's checkout.
 * export const square = defineConnection({
 *   name: "square",
 *   provider: "square",
 *   owner: "app",
 *   scopes: "ITEMS_READ ITEMS_WRITE INVENTORY_READ INVENTORY_WRITE ORDERS_WRITE PAYMENTS_WRITE",
 * });
 * ```
 *
 * `buildManifest({ connections: [googleConn, square] })` carries these
 * into the manifest; the runtime auto-creates the `_Connection` entity
 * and exposes `ctx.connections.get("square")` to actions.
 */
export function defineConnection(cfg: ConnectionConfig): ManifestConnection {
  if (cfg.fields && cfg.fields.length > 0 && cfg.kind !== "api_key") {
    throw new Error(`defineConnection("${cfg.name}"): fields apply to kind "api_key" only`);
  }
  return {
    name: cfg.name,
    provider: cfg.provider,
    ...(cfg.scopes ? { scopes: cfg.scopes } : {}),
    ...(cfg.owner && cfg.owner !== "user" ? { owner: cfg.owner } : {}),
    ...(cfg.kind && cfg.kind !== "oauth" ? { kind: cfg.kind } : {}),
    ...(cfg.fields && cfg.fields.length > 0 ? { fields: [...cfg.fields] } : {}),
  };
}

/**
 * Build the manifest's `llm` block from the user-facing camelCase
 * config. Returns the snake_case shape the Rust runtime parses.
 *
 * ```ts
 * export default {
 *   llm: llm({
 *     provider: "anthropic",
 *     defaultModel: "claude-opus-5",
 *     allowedModels: ["claude-opus-5", "claude-haiku-4-5"],
 *   }),
 * }
 * ```
 *
 * The runtime checks `providers` when it starts and refuses to open
 * with a bad declaration, so the error names the problem at boot.
 */
export function llm(cfg: LlmConfig = {}): ManifestLlmConfig {
  const out: ManifestLlmConfig = {};
  if (cfg.provider) out.provider = cfg.provider;
  if (cfg.defaultModel) out.default_model = cfg.defaultModel;
  if (cfg.allowedModels && cfg.allowedModels.length > 0) {
    out.allowed_models = cfg.allowedModels;
  }
  const providers = Object.entries(cfg.providers ?? {});
  if (providers.length > 0) {
    out.providers = providers.map(([name, p]) => ({
      name,
      protocol: p.protocol,
      base_url: p.baseUrl,
      api_key_env: p.apiKeyEnv,
      models: [...p.models],
    }));
  }
  return out;
}

export type ManifestAuthConfig = {
  user: {
    entity: string;
    expose: string[];
    hide: string[];
    admin_field?: string;
  };
  session: {
    expires_in: number;
    cookie_cache: {
      enabled: boolean;
      max_age: number;
      claims: string[];
    };
  };
  org: {
    entity: string;
    member_entity: string;
    invite_entity: string;
    disabled: boolean;
    federation?: {
      provider: string;
      external_id_field: string;
      remove_missing: boolean;
      role_map?: Record<string, string>;
      disable_local_create: boolean;
    };
  };
  org_roles: string[];
  trusted_origins: string[];
  on_delete_account?: string;
  signup?: {
    allow?: string[];
    invite_entity?: string;
  };
};

const BUILTIN_ORG_ROLES = new Set(["owner", "admin", "member"]);
const ORG_ROLE_PATTERN = /^[a-z][a-z0-9_-]{0,63}$/;

function validateOrgRoles(roles: string[]): string[] {
  const seen = new Set<string>();
  return roles.map((role) => {
    if (!ORG_ROLE_PATTERN.test(role)) {
      throw new Error(
        `Invalid organization role "${role}". Roles must match ${ORG_ROLE_PATTERN}`,
      );
    }
    if (BUILTIN_ORG_ROLES.has(role)) {
      throw new Error(
        `Organization role "${role}" is built in and must not be redeclared`,
      );
    }
    if (seen.has(role)) {
      throw new Error(`Duplicate organization role "${role}"`);
    }
    seen.add(role);
    return role;
  });
}

/**
 * Build the manifest's `auth` block from the user-facing camelCase
 * config. Translates to the snake_case shape the Rust runtime expects.
 *
 * Defaults match `pylon_kernel::ManifestAuthConfig::default()` so
 * passing nothing is equivalent to omitting the `auth({...})` call.
 */
export function auth(cfg: AuthConfig = {}): ManifestAuthConfig {
  return {
    user: {
      entity: cfg.user?.entity ?? "User",
      expose: cfg.user?.expose ?? [],
      hide: cfg.user?.hide ?? [],
      ...(cfg.user?.adminField ? { admin_field: cfg.user.adminField } : {}),
    },
    session: {
      expires_in: cfg.session?.expiresIn ?? 30 * 24 * 60 * 60,
      cookie_cache: {
        enabled: cfg.session?.cookieCache?.enabled ?? false,
        max_age: cfg.session?.cookieCache?.maxAge ?? 5 * 60,
        claims: cfg.session?.cookieCache?.claims ?? ["is_admin", "tenant_id"],
      },
    },
    org: {
      entity: cfg.org?.entity ?? "Org",
      member_entity: cfg.org?.memberEntity ?? "OrgMember",
      invite_entity: cfg.org?.inviteEntity ?? "OrgInvite",
      disabled: cfg.org?.disabled ?? false,
      ...(cfg.org?.federation
        ? {
            federation: {
              provider: cfg.org.federation.provider,
              external_id_field: cfg.org.federation.externalIdField ?? "externalId",
              remove_missing: cfg.org.federation.removeMissing ?? true,
              ...(cfg.org.federation.roleMap && Object.keys(cfg.org.federation.roleMap).length > 0
                ? { role_map: cfg.org.federation.roleMap }
                : {}),
              disable_local_create: cfg.org.federation.disableLocalCreate ?? true,
              ...(cfg.org.federation.slugField
                ? { slug_field: cfg.org.federation.slugField }
                : {}),
            },
          }
        : {}),
    },
    org_roles: validateOrgRoles(cfg.orgRoles ?? []),
    trusted_origins: cfg.trustedOrigins ?? [],
    ...(cfg.onDeleteAccount ? { on_delete_account: cfg.onDeleteAccount } : {}),
    ...(cfg.signup ? { signup: signupConfig(cfg.signup) } : {}),
  };
}

const SIGNUP_EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const SIGNUP_DOMAIN = /^@[^\s@.][^\s@]*\.[^\s@]*[^\s@.]$/;

/** `auth({ signup })` in the manifest's shape. Throws on an `allow`
 *  entry that is not an email or an `@domain`, the same rule the runtime
 *  applies at startup. */
function signupConfig(
  signup: NonNullable<AuthConfig["signup"]>,
): NonNullable<ManifestAuthConfig["signup"]> {
  const allow = (signup.allow ?? []).map((entry) => {
    const value = entry.trim().toLowerCase();
    if (!SIGNUP_EMAIL.test(value) && !SIGNUP_DOMAIN.test(value)) {
      throw new Error(
        `auth.signup.allow entry "${entry}" is not an email or an @domain, for example "ada@example.com" or "@example.com"`,
      );
    }
    return value;
  });
  return {
    ...(allow.length > 0 ? { allow } : {}),
    ...(signup.invites ? { invite_entity: signup.invites } : {}),
  };
}

function isManifestAuthConfig(
  cfg: ManifestAuthConfig | AuthConfig,
): cfg is ManifestAuthConfig {
  return "trusted_origins" in cfg;
}

/** The framework entities behind `agent()`. Plain synced entities so
 *  every existing surface (sync, policies, codegen, migrate) applies. */
function agentEntities(): EntityDefinition[] {
  return [
    entity(
      "AgentRun",
      {
        agent: field.string(),
        status: field.string(),
        // User-scoped, deliberately NOT tenantId-scoped: a tenantId
        // field would trip TenantScopePlugin's auto-scoping and reject
        // callers with no active organization. Apps needing org-scoped
        // agent visibility declare their own AgentRun (injection
        // defers to app-declared entities).
        userId: field.string().optional(),
        title: field.string().optional(),
        // Resumable-stream id of the CURRENT generation — another
        // device attaches to live tokens via resumeStream(streamId).
        // Owner-scoped by policy, so it never leaks across users.
        streamId: field.string().optional(),
        error: field.string().optional(),
        // Steering queue: messages sent while a generation was in
        // flight. The loop drains them at its next turn boundary and
        // folds them into the transcript in a replayable position.
        // Writes here deliberately leave updatedAt alone — that column
        // is the liveness clock the staleness takeover reads.
        pendingInput: field.json().optional(),
        // Cooperative cancel. The loop clears it when it acts, and a
        // new turn's claim clears one left by a generation that died
        // before honouring it.
        cancelRequested: field.boolean().optional(),
        // Cumulative model↔tool round-trips across every invocation of
        // this run. `maxSteps` bounds one invocation, not this.
        steps: field.int().optional(),
        // What server code passed as `context` to ctx.agents.run; the
        // tools receive it as `run.context`. Written by server code only.
        context: field.json().optional(),
        createdAt: field.datetime(),
        updatedAt: field.datetime(),
      },
      {
        indexes: [
          { name: "by_user", fields: ["userId"], unique: false },
        ],
        // Replicate only the caller's own runs. The explicit
        // null-guard matters: the policy engine evaluates null == null
        // as TRUE, so without it an anonymous visitor could read any
        // run that somehow ended up ownerless.
        sync: { where: "auth.userId != null && data.userId == auth.userId" },
      },
    ),
    entity(
      "AgentMessage",
      {
        runId: field.id("AgentRun"),
        userId: field.string().optional(),
        seq: field.int(),
        role: field.string(),
        content: field.json(),
        createdAt: field.datetime(),
      },
      {
        indexes: [
          // Unique: the loop is the only writer and single-writer per
          // run; a racing duplicate fails loudly instead of garbling
          // the transcript.
          { name: "by_run", fields: ["runId", "seq"], unique: true },
        ],
        sync: { where: "auth.userId != null && data.userId == auth.userId" },
      },
    ),
  ];
}

/** Owner-only reads; every client write denied — the agent loop's
 *  internal mutations (server-side) are the only writer. */
function agentPolicies(): PolicyDefinition[] {
  const lockdown = {
    allowInsert: "false",
    allowUpdate: "false",
    allowDelete: "false",
  };
  // The `auth.userId != null` guard is load-bearing: the policy
  // engine evaluates null == null as TRUE, so a bare equality would
  // hand ownerless rows to every anonymous caller.
  return [
    {
      name: "agent_run_owner",
      entity: "AgentRun",
      allowRead: "auth.userId != null && data.userId == auth.userId",
      ...lockdown,
    },
    {
      name: "agent_message_owner",
      entity: "AgentMessage",
      allowRead: "auth.userId != null && data.userId == auth.userId",
      ...lockdown,
    },
  ];
}

export function buildManifest(options: {
  name: string;
  version: string;
  entities: EntityDefinition[];
  routes: RouteDefinition[];
  queries?: QueryDefinition[];
  actions?: ActionDefinition[];
  policies?: PolicyDefinition[];
  auth?: ManifestAuthConfig | AuthConfig;
  llm?: ManifestLlmConfig;
  connections?: ManifestConnection[];
  crons?: ManifestCron[];
  fonts?: ManifestFont[];
  /** Environment variables this app cannot run correctly without. Declare
   *  the ones whose absence is silent — a public origin baked into a script,
   *  a webhook secret, an API base URL. `pylon deploy` checks them against
   *  the project's secrets and refuses to ship when one is missing.
   *
   *  ```ts
   *  requiredEnv: [
   *    requireEnv("SITE_URL", "this app's public origin; baked into /widget.js"),
   *  ]
   *  ```
   */
  requiredEnv?: ManifestRequiredEnv[];
  /** Production build settings for `pylon build`. See `BuildConfig`. */
  build?: BuildConfig;
  /** Realtime shard kinds. See `shard`. */
  shards?: ManifestShard[];
  /** Processes that run beside the app on their own machine. See `service`. */
  services?: ManifestService[];
  /** Installable app that opens without a network. See `OfflineConfig`. */
  offline?: OfflineConfig;
  /** Set by `discoverFunctions()` (spread its result into this call).
   *  When true, the framework's AgentRun/AgentMessage entities and
   *  their owner-scoping policies are appended to the manifest —
   *  unless the app already declares entities with those names. */
  hasAgents?: boolean;
}): AppManifest {
  // Pull policies attached via the fluent `e.entity().policies(...)`
  // chain onto the top-level policies list. Without this, fluent
  // apps would register entities without policies and every read
  // would default-deny. Existing apps using the procedural API
  // (`entity()` + separate `policy({...})` exports) are unaffected
  // because `extractAttachedPolicies` returns an empty array for
  // them. Concat order: top-level policies first (explicit beats
  // attached), then anything pulled off entities.
  //
  // Stamp a name if the fluent caller omitted it — `name` is
  // technically required on PolicyDefinition but the docs imply you
  // can `.policies(policy({ allowRead: "..." }))` without one. Auto-
  // derive from the entity + a counter so two attached policies
  // don't collide.
  if (options.build) validateBuildConfig(options.build);
  const offline = options.offline ? normalizeOfflineConfig(options.offline) : undefined;
  const shardNames = new Set<string>();
  for (const def of options.shards ?? []) {
    validateShard(def);
    if (shardNames.has(def.name)) {
      throw new Error(`buildManifest: two shard kinds are named "${def.name}"`);
    }
    shardNames.add(def.name);
  }
  const serviceNames = new Set<string>();
  const serviceAppEnv = new Set<string>();
  for (const def of options.services ?? []) {
    validateService(def);
    if (serviceNames.has(def.name)) {
      throw new Error(`buildManifest: two services are named "${def.name}"`);
    }
    serviceNames.add(def.name);
    if (def.per !== undefined && !options.entities.some((ent) => ent.name === def.per)) {
      throw new Error(`buildManifest: service "${def.name}": per names "${def.per}", which is not an entity of this app`);
    }
    for (const name of [def.urlEnv, def.tokenEnv]) {
      if (name === undefined) continue;
      if (serviceAppEnv.has(name)) {
        throw new Error(`buildManifest: two services set the app's ${name}`);
      }
      serviceAppEnv.add(name);
    }
  }
  if (serviceNames.size > 8) throw new Error("buildManifest: an app can declare up to 8 services");
  const attached: PolicyDefinition[] = [];
  for (const ent of options.entities) {
    const extracted = extractAttachedPolicies(ent);
    extracted.forEach((p, i) => {
      attached.push({
        ...p,
        name: p.name && p.name.length > 0
          ? p.name
          : `${(p.entity ?? ent.name).toLowerCase()}_attached_${i}`,
      });
    });
  }
  const allPolicies = [...(options.policies ?? []), ...attached];
  // Agent run state: when any `agent()` exists, its durable state lives
  // in two ORDINARY synced entities — owner-scoped reads, client writes
  // denied (the loop's internal mutations are the only writer). Being
  // plain entities means sync replication, codegen types, `pylon
  // migrate`, and `db.useQuery("AgentMessage", ...)` all just work.
  const allEntities = [...options.entities];
  const hasAgents =
    options.hasAgents ??
    (options.actions ?? []).some((a) => a.isAgent === true);
  if (hasAgents) {
    const taken = new Set(allEntities.map((e) => e.name));
    for (const ent of agentEntities()) {
      if (!taken.has(ent.name)) allEntities.push(ent);
    }
    const declaredFor = new Set(
      allPolicies.map((p) => p.entity).filter(Boolean),
    );
    for (const pol of agentPolicies()) {
      if (!declaredFor.has(pol.entity)) allPolicies.push(pol);
    }
  }
  return {
    manifest_version: MANIFEST_VERSION,
    name: options.name,
    version: options.version,
    entities: entitiesToManifest(allEntities),
    routes: routesToManifest(options.routes),
    queries: queriesToManifest(options.queries ?? []),
    actions: actionsToManifest(options.actions ?? []),
    policies: policiesToManifest(allPolicies),
    auth: options.auth
      ? isManifestAuthConfig(options.auth)
        ? options.auth
        : auth(options.auth)
      : auth(),
    ...(options.llm && Object.keys(options.llm).length > 0
      ? { llm: options.llm }
      : {}),
    ...(options.connections && options.connections.length > 0
      ? { connections: options.connections }
      : {}),
    ...(options.crons && options.crons.length > 0
      ? { crons: options.crons }
      : {}),
    ...(options.fonts && options.fonts.length > 0
      ? { fonts: options.fonts }
      : {}),
    ...(options.requiredEnv && options.requiredEnv.length > 0
      ? { requiredEnv: options.requiredEnv }
      : {}),
    ...(options.build && Object.keys(options.build).length > 0
      ? { build: options.build }
      : {}),
    ...(options.shards && options.shards.length > 0
      ? { shards: options.shards }
      : {}),
    ...(options.services && options.services.length > 0
      ? { services: options.services }
      : {}),
    ...(offline ? { offline } : {}),
  };
}

/**
 * Declare an environment variable the app cannot run correctly without.
 *
 * This exists for the failures that are invisible. A missing database URL
 * crashes on the first query and someone notices in a minute; a missing
 * public origin gets baked into a script tag, served to a customer's
 * website, and nothing errors anywhere — the data just never arrives.
 *
 * `pylon deploy` reads these off the manifest, compares them against the
 * project's secrets, and refuses to ship when one is missing.
 *
 * Write the consequence in `description`, not the category: "the public
 * origin baked into /widget.js" tells the person reading the failure what
 * breaks, and "site URL" does not.
 */
export function requireEnv(
  name: string,
  description: string,
): ManifestRequiredEnv {
  return { name, description };
}

// ---------------------------------------------------------------------------
// Studio configuration — re-exports
// ---------------------------------------------------------------------------

export {
  defineStudioConfig,
  defineStudioExtensions,
  type BrandConfig,
  type ThemeConfig,
  type ThemeAccent,
  type ThemeAppearance,
  type IconName,
  type SidebarConfig,
  type SidebarSection,
  type SidebarItem,
  type SidebarPageItem,
  type SidebarResourceItem,
  type SidebarLinkItem,
  type SidebarHeadingItem,
  type SidebarFooter,
  type SidebarFooterCard,
  type SidebarFooterCustom,
  type ResourceConfig,
  type ResourceListConfig,
  type ColumnConfig,
  type ColumnRenderer,
  type RendererKind,
  type RendererText,
  type RendererAvatar,
  type RendererBadge,
  type RendererDate,
  type RendererLink,
  type RendererBoolean,
  type RendererNumber,
  type RendererJson,
  type RendererCustom,
  type BulkAction,
  type RowAction,
  type PageConfig,
  type StudioConfig,
  type StudioCellRendererProps,
  type StudioPageProps,
  type StudioExtensions,
} from "./studio";

// ---------------------------------------------------------------------------
// Fluent schema API (`e` namespace)
//
// `entity(name, fields, options)` + `field.*` + `policy({...})` are the
// stable foundation — every dependent app uses them today. The fluent
// API below sits on top and compiles down to the same EntityDefinition
// + PolicyDefinition shapes the runtime already understands, so both
// styles can coexist forever. The fluent shape just reads better in
// docs + marketing snippets:
//
// ```ts
// export const Order = e.entity("Order", {
//   customer:  field.id("Customer"),
//   total:     field.int(),
//   status:    field.enum(["pending", "paid", "failed"]),
//   createdAt: field.datetime().defaultNow(),
// })
//   .indexes(e.idx("customer", "createdAt"), e.idx("status"))
//   .policies(policy({
//     allowRead:  "auth.userId == data.customer || auth.hasRole('admin')",
//     allowUpdate: "auth.hasRole('admin')",
//   }))
//   .behaviors([timestamps, softDelete]);
// ```
//
// Behaviors are field-injection helpers. `timestamps` adds
// `createdAt` + `updatedAt` to the entity fields; `softDelete` adds
// `deletedAt`. They mutate the EntityDefinition's fields before the
// runtime sees it, so the rest of the framework (storage, sync,
// policy gates) treats them as ordinary columns. Auto-stamping
// (filling `now()` on insert/update) needs runtime support — landing
// in a follow-up patch via the `defaultExpr: "now"` marker the
// builder records.
// ---------------------------------------------------------------------------

/**
 * Behavior — a function that mutates the entity definition before it's
 * registered. Implementations should be idempotent (the user can list
 * the same behavior twice without breaking the schema).
 */
export interface Behavior {
  /** Stable identifier — surfaced in the manifest for tooling, lets a
   *  pass-through inspector see which behaviors are active. */
  readonly id: string;
  apply(def: EntityDefinition): EntityDefinition;
}

/**
 * `timestamps` — auto-add `createdAt` + `updatedAt` datetime fields.
 * The `defaultNow()` marker on each tells the runtime to fill `now()`
 * on insert (and on update for `updatedAt`). Wiring lands with the
 * runtime patch — until then, app code can still set the values
 * manually and the fields exist on the row.
 */
export const timestamps: Behavior = {
  id: "timestamps",
  apply(def) {
    const fields = { ...def.fields };
    if (!fields.createdAt) {
      fields.createdAt = (field.datetime() as FieldBuilder & {
        defaultNow?: () => FieldBuilder;
      }).defaultNow?.() ?? field.datetime();
    }
    if (!fields.updatedAt) {
      fields.updatedAt = (field.datetime() as FieldBuilder & {
        defaultNow?: () => FieldBuilder;
        updateOnWrite?: () => FieldBuilder;
      }).defaultNow?.() ?? field.datetime();
    }
    return { ...def, fields };
  },
};

/**
 * `softDelete` — auto-add a nullable `deletedAt` datetime field.
 * Rows with `deletedAt != null` are filtered from default reads
 * (TS-side filtering today; runtime filter lands in the follow-up).
 */
export const softDelete: Behavior = {
  id: "softDelete",
  apply(def) {
    const fields = { ...def.fields };
    if (!fields.deletedAt) {
      fields.deletedAt = field.datetime().optional();
    }
    return { ...def, fields };
  },
};

/**
 * `audit` — marker behavior. Tags the entity for the framework's
 * audit pipeline (writes an `AuditEvent` row per mutation, recording
 * the actor + diff). Runtime hook lands in a follow-up patch — for
 * now the marker is preserved on the manifest so apps can opt in
 * early without breaking later.
 */
export const audit: Behavior = {
  id: "audit",
  apply(def) {
    // No field injection today. The behavior flag is recorded via
    // the EntityBuilder's `_behaviors` list (read off on serialize)
    // so the runtime can pick it up once the audit pipeline lands.
    return def;
  },
};

// `field` builders (`default` / `defaultNow` / `owner` / `enum`) are all
// implemented directly on `buildField` above and typed on the FieldBuilder
// interface, so `field.datetime().defaultNow()` and `field.enum([...])`
// are real, statically-typed chainables — no runtime augmentation needed.

/** Variadic index helper — `e.idx("customer", "createdAt")` reads
 *  better than the options-object form for the common case. */
function idx(...fields: string[]): IndexDefinition {
  return {
    name: `by_${fields.join("_")}`,
    fields,
    unique: false,
  };
}

interface EntityBuilder {
  readonly _def: EntityDefinition & { behaviors?: string[] };
  indexes(...idxs: IndexDefinition[]): EntityBuilder;
  policies(...policies: PolicyDefinition[]): EntityBuilder;
  behaviors(list: readonly Behavior[]): EntityBuilder;
  relations(...rels: RelationDefinition[]): EntityBuilder;
  search(cfg: SearchConfig): EntityBuilder;
}

/**
 * Internal — `e.entity()` is the public surface. Wraps an
 * EntityDefinition with chainable builders that all return another
 * EntityBuilder so the fluent calls compose freely. The terminal
 * call is implicit: any place the framework expects an
 * EntityDefinition (e.g. `entities: [...]` on the manifest), the
 * builder unwraps via the `_def` getter on access.
 */
function buildEntity(def: EntityDefinition & { behaviors?: string[] }): EntityBuilder {
  const self: EntityBuilder = {
    get _def() {
      return def;
    },
    indexes(...idxs) {
      return buildEntity({
        ...def,
        indexes: [...(def.indexes ?? []), ...idxs],
      });
    },
    policies(..._policies) {
      // Policies aren't carried on the EntityDefinition itself —
      // they live in the manifest's top-level `policies` list. We
      // store them under a non-standard key here so the manifest
      // builder can pluck them off; the export shape stays
      // EntityDefinition-compatible.
      const carried = { ...(def as EntityDefinition & { _attachedPolicies?: PolicyDefinition[] }) };
      const existing = carried._attachedPolicies ?? [];
      const stamped = _policies.map((p) => ({
        ...p,
        // Auto-bind the entity if the policy didn't specify one —
        // this is the whole point of attaching policies via the
        // builder: don't repeat the entity name.
        entity: p.entity ?? def.name,
      }));
      carried._attachedPolicies = [...existing, ...stamped];
      return buildEntity(carried);
    },
    behaviors(list) {
      let next = def;
      for (const b of list) {
        next = b.apply(next);
      }
      return buildEntity({
        ...next,
        behaviors: [...(def.behaviors ?? []), ...list.map((b) => b.id)],
      });
    },
    relations(...rels) {
      return buildEntity({
        ...def,
        relations: [...(def.relations ?? []), ...rels],
      });
    },
    search(cfg) {
      return buildEntity({
        ...def,
        search: cfg,
      });
    },
  };

  // Spread `def` keys onto the builder so anywhere the framework
  // expects an EntityDefinition shape (name, fields, indexes, etc.)
  // sees them directly without unwrapping. Manifest builder paths
  // walk `.name` and `.fields` straight off the builder.
  Object.assign(self, def);
  return self;
}

/**
 * The fluent `e` namespace. Equivalent to the procedural `entity()`
 * function — both produce manifest-compatible definitions, both can
 * be mixed in the same app.
 */
export const e = {
  entity(
    name: string,
    fields: Record<string, FieldBuilder>,
  ): EntityBuilder {
    return buildEntity({ name, fields });
  },
  idx,
};

/**
 * Extract attached policies from a fluent entity. The manifest
 * builder calls this when assembling the top-level `policies` list,
 * so apps using the fluent `.policies(...)` chain don't have to
 * register policies separately at the manifest root.
 *
 * Returns an empty array for entities produced by the procedural
 * `entity()` API — those apps register policies the old way.
 */
export function extractAttachedPolicies(
  e: EntityDefinition | EntityBuilder,
): PolicyDefinition[] {
  const carried = (e as EntityDefinition & {
    _attachedPolicies?: PolicyDefinition[];
  })._attachedPolicies;
  return carried ?? [];
}
