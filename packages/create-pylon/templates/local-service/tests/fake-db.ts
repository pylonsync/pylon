// An in-memory stand-in for `ctx.db` in function tests. It reads filters the
// way the server does: equality, $gt, $gte, $lt, $lte, $not and $in,
// `$order` as one field or an array of one-field objects, and $offset. Like
// the server, it refuses a `$order` object with more than one field. Like a
// server with a small PYLON_QUERY_MAX_LIMIT, it returns at most `maxLimit`
// rows from any query, whatever `$limit` asks for.

export type Row = Record<string, unknown> & { id: string };
type Filter = Record<string, unknown>;

function compare(a: unknown, b: unknown): number {
  const x = String(a ?? "");
  const y = String(b ?? "");
  if (typeof a === "number" && typeof b === "number") return a - b;
  return x < y ? -1 : x > y ? 1 : 0;
}

/** The sort fields of a `$order`, in priority order. */
function orderOf(spec: unknown): Array<[string, string]> {
  if (spec === undefined) return [["id", "asc"]];
  const parts = Array.isArray(spec) ? spec : [spec];
  return parts.map((part) => {
    const fields = Object.entries(part as Record<string, string>);
    if (fields.length !== 1 || (fields[0][1] !== "asc" && fields[0][1] !== "desc")) {
      throw Object.assign(new Error(`fake db: bad $order ${JSON.stringify(spec)}`), { code: "INVALID_ORDER" });
    }
    return fields[0];
  });
}

function matches(row: Row, filter: Filter): boolean {
  return Object.entries(filter).every(([field, want]) => {
    if (field.startsWith("$")) return true;
    const have = row[field];
    if (want === null) return have === null || have === undefined;
    if (typeof want !== "object") return have === want;
    return Object.entries(want as Filter).every(([op, value]) => {
      switch (op) {
        case "$gt":
          return compare(have, value) > 0;
        case "$gte":
          return compare(have, value) >= 0;
        case "$lt":
          return compare(have, value) < 0;
        case "$lte":
          return compare(have, value) <= 0;
        case "$not":
          return value === null ? have !== null && have !== undefined : have !== value;
        case "$in":
          return (value as unknown[]).includes(have);
        default:
          throw new Error(`fake db: unknown operator ${op}`);
      }
    });
  });
}

export function fakeDb(maxLimit: number) {
  const tables = new Map<string, Row[]>();
  const log: string[] = [];
  let seq = 0;
  const table = (name: string) => {
    if (!tables.has(name)) tables.set(name, []);
    return tables.get(name)!;
  };

  const reader = {
    // Copies, like the server: a later update does not change a row read before it.
    async get(entity: string, id: string) {
      const row = table(entity).find((r) => r.id === id);
      return row ? { ...row } : null;
    },
    async lookup(entity: string, field: string, value: unknown) {
      const row = table(entity).find((r) => r[field] === value);
      return row ? { ...row } : null;
    },
    async list(entity: string) {
      return table(entity).slice(0, maxLimit).map((r) => ({ ...r }));
    },
    async query(entity: string, filter: Filter) {
      log.push(`query ${entity}`);
      const order = orderOf(filter.$order);
      const rows = table(entity)
        .filter((r) => matches(r, filter))
        .sort((a, b) => {
          for (const [field, dir] of order) {
            const c = compare(a[field], b[field]);
            if (c !== 0) return dir === "desc" ? -c : c;
          }
          return 0;
        });
      const offset = typeof filter.$offset === "number" ? filter.$offset : 0;
      const limit = typeof filter.$limit === "number" ? Math.min(filter.$limit, maxLimit) : maxLimit;
      return rows.slice(offset, offset + limit).map((r) => ({ ...r }));
    },
    async count(entity: string, filter: Filter = {}) {
      log.push(`count ${entity}`);
      return table(entity).filter((r) => matches(r, filter)).length;
    },
  };
  const writer = {
    ...reader,
    async insert(entity: string, data: Record<string, unknown>) {
      const id = `${entity.toLowerCase()}_${String(++seq).padStart(5, "0")}`;
      table(entity).push({ ...data, id });
      return id;
    },
    async update(entity: string, id: string, patch: Record<string, unknown>) {
      const row = table(entity).find((r) => r.id === id);
      if (row) Object.assign(row, patch);
    },
    async delete(entity: string, id: string) {
      const rows = table(entity);
      const i = rows.findIndex((r) => r.id === id);
      if (i !== -1) rows.splice(i, 1);
    },
    async advisoryLock(key: string) {
      log.push(`lock ${key}`);
    },
  };
  const db = { ...writer, unsafe: writer };
  return { db, table, log };
}

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;

/** Run a function definition's handler with a fake ctx. */
export function run(def: unknown, ctx: unknown, args: Record<string, unknown> = {}) {
  return (def as { handler: Handler }).handler(ctx, args);
}

/** A ctx for `userId`, with the given env, over `db`. */
export function fakeCtx(db: ReturnType<typeof fakeDb>["db"], userId: string, env: Record<string, string> = {}) {
  return {
    auth: { userId },
    env,
    db,
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
}
