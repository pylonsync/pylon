// A stand-in for a function's `ctx`, for calling a server function's handler
// in a test. Rows live in plain arrays. `maxLimit` clamps `$limit` the way
// PYLON_QUERY_MAX_LIMIT does, so a paging loop has to handle short pages.

type Row = Record<string, unknown> & { id: string };

export interface FakeCtx {
  tables: Record<string, Row[]>;
  /** Every lock and query, in order, such as "lock:invite:sam@x.com". */
  calls: string[];
  ctx: {
    auth: { userId: string };
    error: (code: string, message: string) => Error;
    db: Record<string, unknown>;
  };
}

export function fakeCtx(
  tables: Record<string, Row[]>,
  { maxLimit = 10_000, userId = "u1" }: { maxLimit?: number; userId?: string } = {},
): FakeCtx {
  const calls: string[] = [];
  let next = 1;
  const rows = (entity: string) => (tables[entity] ??= []);
  const matches = (row: Row, filter: Record<string, unknown>) =>
    Object.entries(filter).every(([key, value]) => key.startsWith("$") || row[key] === value);

  function query(entity: string, filter: Record<string, unknown> = {}) {
    calls.push(`query:${entity}`);
    let found = rows(entity).filter((row) => matches(row, filter));
    const order = filter.$order as Record<string, string> | undefined;
    if (order) {
      const [[key, dir]] = Object.entries(order);
      found = [...found].sort((a, b) => {
        const x = a[key] as number | string;
        const y = b[key] as number | string;
        const c = x < y ? -1 : x > y ? 1 : 0;
        return dir === "desc" ? -c : c;
      });
    }
    const offset = Number(filter.$offset ?? 0);
    const limit = Math.min(Number(filter.$limit ?? maxLimit), maxLimit);
    return Promise.resolve(found.slice(offset, offset + limit));
  }
  function insert(entity: string, data: Record<string, unknown>) {
    const id = `${entity.toLowerCase()}${next++}`;
    rows(entity).push({ ...data, id });
    return Promise.resolve(id);
  }
  function update(entity: string, id: string, data: Record<string, unknown>) {
    const row = rows(entity).find((r) => r.id === id);
    if (row) Object.assign(row, data);
    return Promise.resolve(!!row);
  }
  function remove(entity: string, id: string) {
    const before = rows(entity).length;
    tables[entity] = rows(entity).filter((r) => r.id !== id);
    return Promise.resolve(tables[entity].length < before);
  }
  const writes = { insert, update, delete: remove };
  return {
    tables,
    calls,
    ctx: {
      auth: { userId },
      error: (code, message) => Object.assign(new Error(message), { code }),
      db: {
        advisoryLock: (key: string) => {
          calls.push(`lock:${key}`);
          return Promise.resolve();
        },
        get: (entity: string, id: string) =>
          Promise.resolve(rows(entity).find((r) => r.id === id) ?? null),
        query,
        count: (entity: string, filter: Record<string, unknown> = {}) =>
          Promise.resolve(rows(entity).filter((row) => matches(row, filter)).length),
        ...writes,
        unsafe: { ...writes, query },
      },
    },
  };
}
