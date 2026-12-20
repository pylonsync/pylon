export interface Todo {
  id: string;
  title: string;
  done: boolean;
  sortKey?: number | null;
  createdAt?: string | null;
}

export type TodoFilter = "all" | "active" | "done";

export const FILTERS: Array<{ id: TodoFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "active", label: "Active" },
  { id: "done", label: "Done" },
];

/** The todos a filter shows. */
export function filterTodos(todos: Todo[], filter: TodoFilter): Todo[] {
  if (filter === "active") return todos.filter((todo) => !todo.done);
  if (filter === "done") return todos.filter((todo) => todo.done);
  return todos;
}

/** The number of todos each filter shows. */
export function countTodos(todos: Todo[]): Record<TodoFilter, number> {
  const done = todos.filter((todo) => todo.done).length;
  return { all: todos.length, active: todos.length - done, done };
}

/**
 * List order: by `sortKey`, then by creation time. A row with no `sortKey`
 * sorts by `createdAt`, so new rows go to the end. A row with neither is a
 * new todo that the server has not stamped yet (`db.insert` shows it before
 * the server answers, and offline it stays that way), so it goes last.
 */
export function sortTodos(todos: Todo[]): Todo[] {
  const key = (todo: Todo) => {
    if (todo.sortKey != null) return todo.sortKey;
    const created = Date.parse(todo.createdAt ?? "");
    return Number.isNaN(created) ? Number.POSITIVE_INFINITY : created;
  };
  // Array.prototype.sort is stable, so rows with equal keys keep their order.
  return [...todos].sort((a, b) => {
    const ka = key(a);
    const kb = key(b);
    return ka === kb ? 0 : ka < kb ? -1 : 1;
  });
}

/**
 * True when a write to one of `ids` is still queued on this device. Offline,
 * `db.insert`, `db.update` and `db.delete` resolve once the write is queued,
 * so the toast must not say the change reached the server.
 */
export function isQueued(pending: { kind: string; rowId: string }[], kind: string, ids: string[]): boolean {
  return pending.some((w) => w.kind === kind && ids.includes(w.rowId));
}

/** A write in the sync outbox, as `useOutbox` returns it. */
export interface OutboxWrite {
  id: string;
  kind: string;
  rowId: string;
  data?: Record<string, unknown>;
  createdAt?: number;
  error?: string;
}

/** What a failed write tried to do, for the alert that offers Retry. */
export function describeWrite(write: OutboxWrite, todos: Todo[]): { action: string; title: string | null } {
  const row = todos.find((t) => t.id === write.rowId);
  const sent = typeof write.data?.title === "string" ? (write.data.title as string) : null;
  if (write.kind === "insert") return { action: "The server did not add the todo", title: sent };
  if (write.kind === "delete") {
    return { action: "The server did not delete the todo", title: row?.title ?? null };
  }
  if (write.kind === "update" && sent !== null) {
    return { action: "The server did not rename the todo", title: sent };
  }
  if (write.kind === "update" && typeof write.data?.done === "boolean") {
    return {
      action: write.data.done ? "The server did not mark the todo as done" : "The server did not mark the todo as active",
      title: row?.title ?? null,
    };
  }
  return { action: "The server did not change the todo", title: row?.title ?? null };
}

/** The mark a delete leaves in the record: it replaces every field. */
const ALL = "*";

/**
 * Per op id, the fields that later writes to the same todo set over that
 * write (`"*"` after a later delete). The app keeps it on the device
 * (`replacedStore`), so it holds after a reload and in every tab. "Later"
 * never comes from a clock: the sync engine's `createdAt` is the device
 * time, which can repeat or go back.
 */
export type Replaced = Record<string, string[]>;

/** The writes grouped by todo. */
export function byTodo(writes: OutboxWrite[]): Map<string, OutboxWrite[]> {
  const map = new Map<string, OutboxWrite[]>();
  for (const write of writes) {
    const list = map.get(write.rowId);
    if (list) list.push(write);
    else map.set(write.rowId, [write]);
  }
  return map;
}

/**
 * Records that a write of `fields` (null for a delete) replaces the earlier
 * writes in `earlier`, the writes to the same todo that were in the outbox
 * before it. An update replaces those fields of earlier updates. A delete
 * replaces earlier updates and deletes. Returns true when `record` changed.
 */
export function recordLaterWrite(record: Replaced, earlier: OutboxWrite[], fields: string[] | null): boolean {
  let changed = false;
  for (const write of earlier) {
    if (write.kind !== "update" && !(write.kind === "delete" && fields === null)) continue;
    const known = record[write.id] ?? [];
    if (known.includes(ALL)) continue;
    let added: string[];
    if (fields === null) added = [ALL];
    else {
      const own = Object.keys(write.data ?? {});
      added = own.filter((field) => fields.includes(field) && !known.includes(field));
    }
    if (added.length === 0) continue;
    record[write.id] = [...known, ...added];
    changed = true;
  }
  return changed;
}

/**
 * The failed writes that later writes replace: an update whose every field
 * a later write set, or an update or delete followed by a delete. A Retry of
 * one would undo the later write, because the sync engine sends a retried
 * write after the queued ones.
 */
export function replacedFailures(failed: OutboxWrite[], record: Replaced): string[] {
  return failed
    .filter((write) => {
      const later = record[write.id];
      if (!later) return false;
      if (later.includes(ALL)) return true;
      const own = Object.keys(write.data ?? {});
      return write.kind === "update" && own.length > 0 && own.every((field) => later.includes(field));
    })
    .map((write) => write.id);
}

/**
 * Arrival order of outbox writes in this tab. A write that shows up after
 * another write to the same todo is later than it. Writes from other tabs
 * reach the outbox this way, and their order needs no clock.
 */
export class ArrivalOrder {
  private seen = new Set<string>();
  private started = false;

  /**
   * Records, for each write that this call sees for the first time, what it
   * replaces in the writes seen before. The first call only notes the
   * writes: their order is not known. Returns true when `record` changed.
   */
  observe(writes: OutboxWrite[], record: Replaced): boolean {
    const fresh = writes.filter((write) => !this.seen.has(write.id));
    let changed = false;
    if (this.started && fresh.length > 0) {
      const known = byTodo(writes.filter((write) => this.seen.has(write.id)));
      for (const write of fresh) {
        if (write.kind === "insert") continue;
        const earlier = known.get(write.rowId);
        if (earlier && recordLaterWrite(record, earlier, write.kind === "delete" ? null : Object.keys(write.data ?? {}))) {
          changed = true;
        }
      }
    }
    for (const write of fresh) this.seen.add(write.id);
    this.started = true;
    return changed;
  }
}

/** The most op ids the record keeps. Older ones go first. */
export const REPLACED_LIMIT = 500;
const REPLACED_KEY = "todos:replaced-writes";

/**
 * The record in `storage` (localStorage in the app). It reads the stored
 * value before each change, so the tabs add to the same record. Without
 * storage (private mode, a full quota) the record lasts until the tab
 * closes.
 */
export function replacedStore(storage: Pick<Storage, "getItem" | "setItem"> | null) {
  let memory: Replaced = {};
  const load = (): Replaced => {
    if (!storage) return memory;
    try {
      const value = JSON.parse(storage.getItem(REPLACED_KEY) ?? "{}") as unknown;
      return value && typeof value === "object" && !Array.isArray(value) ? (value as Replaced) : {};
    } catch {
      return memory;
    }
  };
  const save = (record: Replaced) => {
    const ids = Object.keys(record);
    const kept = ids.length > REPLACED_LIMIT ? ids.slice(ids.length - REPLACED_LIMIT) : ids;
    memory = Object.fromEntries(kept.map((id) => [id, record[id]]));
    try {
      storage?.setItem(REPLACED_KEY, JSON.stringify(memory));
    } catch {
      // The record stays in memory.
    }
  };
  return {
    load,
    /** Applies `change` to the stored record and saves it when it changed. */
    update(change: (record: Replaced) => boolean): Replaced {
      const record = load();
      if (change(record)) save(record);
      return record;
    },
  };
}

/**
 * True when the app cannot reach the server: the browser is offline, or the
 * connection dropped. "connecting" does not count. A tab that is not the
 * multi-tab leader opens no connection and stays "connecting" while the
 * leader sends its writes, so the slow-write notice covers that case.
 */
export function isOffline(browserOnline: boolean, status: string): boolean {
  return !browserOnline || status === "reconnecting" || status === "offline";
}

/** A write the server has not confirmed after this long gets a notice, also online. */
export const SLOW_MS = 3000;

/**
 * Which notice the queued writes get: "offline" when the app has no
 * connection, "slow" when one write waits longer than SLOW_MS, otherwise
 * none. Online, every write waits in the queue until the server answers.
 *
 * `queuedAt` gives the time each write entered the queue. A Retry queues a
 * new write that keeps the first write's `createdAt`, so `createdAt` cannot
 * measure the wait.
 */
export function pendingNotice(
  pending: OutboxWrite[],
  now: number,
  offline: boolean,
  queuedAt: (write: OutboxWrite) => number,
): "offline" | "slow" | null {
  if (pending.length === 0) return null;
  if (offline) return "offline";
  return pending.some((w) => now - queuedAt(w) >= SLOW_MS) ? "slow" : null;
}
