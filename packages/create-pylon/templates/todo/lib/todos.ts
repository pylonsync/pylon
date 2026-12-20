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

/**
 * True when `later`, a write to the same todo, replaces the failed write
 * `earlier`: an update that sets every field `earlier` set, or a delete,
 * which replaces updates and deletes. `fields` is null for a delete.
 */
function replaces(later: { rowId: string; fields: string[] | null }, earlier: OutboxWrite): boolean {
  if (later.rowId !== earlier.rowId) return false;
  if (later.fields === null) return earlier.kind === "update" || earlier.kind === "delete";
  if (earlier.kind !== "update") return false;
  const keys = Object.keys(earlier.data ?? {});
  return keys.length > 0 && keys.every((k) => later.fields!.includes(k));
}

/** The fields a write sets, or null for a delete. */
function writeFields(write: OutboxWrite): string[] | null {
  return write.kind === "delete" ? null : Object.keys(write.data ?? {});
}

/**
 * The failed writes that a later write in the outbox replaces. The later
 * write can be queued or failed. A Retry of a replaced write would undo the
 * later write: the sync engine sends a retried write after the queued ones.
 *
 * "Later" compares `createdAt`. A Retry keeps the time of the first write,
 * so a retried write keeps its place. The rule reads only the outbox, which
 * the sync engine keeps on the device, so it gives the same result after a
 * reload and in every tab.
 */
export function replacedFailures(outbox: { pending: OutboxWrite[]; failed: OutboxWrite[] }): string[] {
  const all = [...outbox.pending, ...outbox.failed];
  return outbox.failed
    .filter((w) =>
      all.some(
        (later) =>
          later.id !== w.id &&
          later.kind !== "insert" &&
          (later.createdAt ?? 0) > (w.createdAt ?? 0) &&
          replaces({ rowId: later.rowId, fields: writeFields(later) }, w),
      ),
    )
    .map((w) => w.id);
}

/**
 * The queued writes that a new write to `rowId` (`fields`, or null for a
 * delete) replaces. `pending` is the queue as it was before the new write
 * was made, so only earlier writes count. The server can refuse one of them
 * after it applied the new write, when the new write is no longer in the
 * outbox; the caller dismisses such a failure.
 */
export function replacedQueued(pending: OutboxWrite[], rowId: string, fields: string[] | null): string[] {
  return pending.filter((w) => replaces({ rowId, fields }, w)).map((w) => w.id);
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
