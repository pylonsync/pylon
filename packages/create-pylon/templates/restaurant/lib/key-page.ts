// Key paging for the owner lists. A page continues after the last row it
// returned, ordered by (key, id). A row that is added or removed between two
// pages does not move the next page, and a server that returns fewer rows
// than asked (PYLON_QUERY_MAX_LIMIT) still moves forward.
//
// A `$order` with two fields is not used: the server reads `$order` as a JSON
// object and sorts its keys, so the order of the two fields is not kept.
// Rows with the same key are read in a second query, ordered by id.

export interface PageCursor {
  /** The key of the last row on the page. */
  at: string;
  /** The id of the last row on the page, or "" for "before every id". */
  id: string;
}

export interface KeyPage<T> {
  rows: T[];
  /** The cursor for the next page, or null when no row is left. */
  next: PageCursor | null;
}

type Filter = Record<string, unknown>;

/** The part of `ctx.db` (or `ctx.db.unsafe`) that paging uses. */
export interface PageReader {
  query(entity: string, filter: Filter): Promise<Record<string, unknown>[]>;
  count(entity: string, filter?: Filter): Promise<number>;
}

export interface KeyPageOptions {
  entity: string;
  /** The rows to page through. A filter on `key` must be an operator object. */
  filter: Filter;
  /** A string or datetime field. */
  key: string;
  dir: "asc" | "desc";
  /** Rows to ask for. The server can return fewer. */
  size: number;
  after: PageCursor | null;
}

/** The largest page an owner list asks for. */
export const MAX_PAGE = 100;

/** Read a page size from a client argument: 1 to MAX_PAGE, else `fallback`. */
export function pageSize(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= MAX_PAGE ? value : fallback;
}

/** Read a cursor from a client argument. Returns null for anything else. */
export function parseCursor(value: unknown): PageCursor | null {
  if (!value || typeof value !== "object") return null;
  const { at, id } = value as Record<string, unknown>;
  if (typeof at !== "string" || typeof id !== "string") return null;
  if (at.length === 0 || at.length > 64 || id.length > 64) return null;
  return { at, id };
}

export async function pageByKey<T extends { id: string }>(db: PageReader, o: KeyPageOptions): Promise<KeyPage<T>> {
  const own = o.filter[o.key];
  if (own !== undefined && (own === null || typeof own !== "object")) {
    throw new Error(`pageByKey: the filter on ${o.key} must be an operator object`);
  }
  // Each cursor comes from a row that matched the filter, so `at` is inside
  // any range the filter puts on the key, and replacing that range is safe.
  const sameKey = (at: string, afterId?: string): Filter => ({
    ...o.filter,
    [o.key]: at,
    ...(afterId === undefined ? {} : { id: { $gt: afterId } }),
  });
  const beyond = (at: string): Filter => ({
    ...o.filter,
    [o.key]: { ...(own as Filter | undefined), [o.dir === "asc" ? "$gt" : "$lt"]: at },
  });
  const keyOf = (row: Record<string, unknown>) => String(row[o.key]);

  const finish = async (rows: T[], cursor: PageCursor): Promise<KeyPage<T>> => {
    const left =
      (await db.count(o.entity, sameKey(cursor.at, cursor.id))) + (await db.count(o.entity, beyond(cursor.at)));
    return { rows, next: left > 0 ? cursor : null };
  };

  // The rest of the rows that share the cursor's key.
  if (o.after) {
    const ties = (await db.query(o.entity, {
      ...sameKey(o.after.at, o.after.id),
      $order: { id: "asc" },
      $limit: o.size,
    })) as T[];
    if (ties.length > 0) return finish(ties, { at: o.after.at, id: ties[ties.length - 1].id });
  }

  const head = (await db.query(o.entity, {
    ...(o.after ? beyond(o.after.at) : o.filter),
    $order: { [o.key]: o.dir },
    $limit: o.size,
  })) as T[];
  if (head.length === 0) return { rows: [], next: null };

  // The page can end inside a group of rows with the same key. Read that
  // last group again by id, so the cursor can continue inside it.
  const lastAt = keyOf(head[head.length - 1]);
  const before = head.filter((row) => keyOf(row) !== lastAt);
  const group = (await db.query(o.entity, { ...sameKey(lastAt), $order: { id: "asc" }, $limit: o.size })) as T[];
  const sign = o.dir === "asc" ? 1 : -1;
  before.sort((a, b) => sign * compare(keyOf(a), keyOf(b)) || compare(a.id, b.id));
  const rows = [...before, ...group];
  return finish(rows, { at: lastAt, id: group.length > 0 ? group[group.length - 1].id : "" });
}

function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}
