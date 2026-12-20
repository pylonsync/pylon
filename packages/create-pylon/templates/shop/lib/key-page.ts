// Key paging for the owner lists. A page continues after the last row it
// returned, ordered by (key, id). A row that is added or removed between two
// pages does not move the next page, and a server that returns fewer rows
// than asked (PYLON_QUERY_MAX_LIMIT) still moves forward.

export interface PageCursor {
  /** The key of the last row on the page. */
  at: string;
  /** The id of the last row on the page. */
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
  /** The field to page by. */
  key: string;
  /**
   * How the key compares when a cursor is checked against the filter's range
   * on it: "datetime" as instants, "string" as strings.
   */
  keyType: "datetime" | "string";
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
  // The queries below replace the filter's range on the key with the cursor,
  // so a cursor outside that range (from another day or tab) gets no rows.
  if (o.after && !inRange(o.after.at, own as Filter | undefined, o.keyType)) return { rows: [], next: null };
  const sameKey = (at: string, afterId?: string): Filter => ({
    ...o.filter,
    [o.key]: at,
    ...(afterId === undefined ? {} : { id: { $gt: afterId } }),
  });
  const beyond = (at: string): Filter => ({
    ...o.filter,
    [o.key]: { ...(own as Filter | undefined), [o.dir === "asc" ? "$gt" : "$lt"]: at },
  });
  // Reads one row at most, so checking for more rows does not grow with the list.
  const any = async (filter: Filter) => (await db.query(o.entity, { ...filter, $limit: 1 })).length > 0;
  const finish = async (rows: T[], cursor: PageCursor): Promise<KeyPage<T>> => {
    const more = (await any(sameKey(cursor.at, cursor.id))) || (await any(beyond(cursor.at)));
    return { rows, next: more ? cursor : null };
  };

  let rows: T[] = [];
  let rest = o.filter;
  if (o.after) {
    // The rest of the rows that share the cursor's key.
    rows = (await db.query(o.entity, {
      ...sameKey(o.after.at, o.after.id),
      $order: { id: "asc" },
      $limit: o.size,
    })) as T[];
    // A short read can be the server's row limit. Fill the page from past
    // the key only when no row with that key is left.
    const lastId = rows.at(-1)?.id;
    if (lastId !== undefined) {
      const cursor = { at: o.after.at, id: lastId };
      if (rows.length >= o.size) return finish(rows, cursor);
      // A row with this key is left, so the next page exists.
      if (await any(sameKey(cursor.at, cursor.id))) return { rows, next: cursor };
    }
    rest = beyond(o.after.at);
  }

  rows.push(
    ...((await db.query(o.entity, {
      ...rest,
      $order: [{ [o.key]: o.dir }, { id: "asc" }],
      $limit: o.size - rows.length,
    })) as T[]),
  );
  const last = rows.at(-1);
  if (!last) return { rows: [], next: null };
  return finish(rows, { at: String(last[o.key as keyof T]), id: last.id });
}

/**
 * True when `value` meets the $gt, $gte, $lt and $lte bounds of `range`. For
 * a datetime key, a value that is not a date is out of range, with or
 * without bounds, and values compare as instants, so "…T05:00:00Z" equals
 * "…T05:00:00.000Z". For a string key, values compare as strings.
 */
function inRange(value: string, range: Filter | undefined, keyType: KeyPageOptions["keyType"]): boolean {
  if (keyType === "datetime" && !Number.isFinite(Date.parse(value))) return false;
  if (!range) return true;
  const order = (a: string, b: string) => {
    if (keyType === "string") return a < b ? -1 : a > b ? 1 : 0;
    const x = Date.parse(a);
    const y = Date.parse(b);
    return Number.isFinite(x) && Number.isFinite(y) ? x - y : Number.NaN;
  };
  // A NaN order fails every bound.
  const bound = (op: string, ok: (c: number) => boolean) =>
    range[op] === undefined || ok(order(value, String(range[op])));
  return bound("$gt", (c) => c > 0) && bound("$gte", (c) => c >= 0) && bound("$lt", (c) => c < 0) && bound("$lte", (c) => c <= 0);
}
