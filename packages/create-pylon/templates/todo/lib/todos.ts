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
 * sorts by `createdAt`, so new rows go to the end.
 */
export function sortTodos(todos: Todo[]): Todo[] {
  const key = (todo: Todo) => todo.sortKey ?? (Date.parse(todo.createdAt ?? "") || 0);
  return [...todos].sort((a, b) => key(a) - key(b));
}
