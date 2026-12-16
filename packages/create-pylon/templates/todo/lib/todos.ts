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

/** `text` cut to `max` characters, for a toast. A title can be a pasted paragraph. */
export function preview(text: string, max = 80): string {
  const chars = Array.from(text);
  return chars.length <= max ? text : `${chars.slice(0, max - 1).join("").trimEnd()}…`;
}
