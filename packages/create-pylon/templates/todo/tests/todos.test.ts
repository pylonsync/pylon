import { expect, test } from "bun:test";
import { countTodos, filterTodos, isQueued, preview, sortTodos, supersededWrites, type Todo } from "../lib/todos";

const todos: Todo[] = [
  { id: "b", title: "Call Sam", done: true, createdAt: "2026-01-02T00:00:00Z" },
  { id: "a", title: "Buy milk", done: false, createdAt: "2026-01-01T00:00:00Z" },
  { id: "c", title: "Pay rent", done: false, sortKey: 0 },
];

test("filters split the list into active and done", () => {
  expect(filterTodos(todos, "all")).toHaveLength(3);
  expect(filterTodos(todos, "active").map((t) => t.id)).toEqual(["a", "c"]);
  expect(filterTodos(todos, "done").map((t) => t.id)).toEqual(["b"]);
  expect(countTodos(todos)).toEqual({ all: 3, active: 2, done: 1 });
});

test("sort uses sortKey, then creation time", () => {
  expect(sortTodos(todos).map((t) => t.id)).toEqual(["c", "a", "b"]);
});

test("a new todo the server has not stamped yet sorts last, not first", () => {
  const pending: Todo = { id: "new", title: "Just added", done: false };
  expect(sortTodos([...todos, pending]).map((t) => t.id)).toEqual(["c", "a", "b", "new"]);
});

test("a write still queued on this device is not reported as synced", () => {
  const pending = [{ kind: "delete", rowId: "a" }];
  expect(isQueued(pending, "delete", ["a", "b"])).toBe(true);
  expect(isQueued(pending, "update", ["a"])).toBe(false);
  expect(isQueued([], "delete", ["a"])).toBe(false);
});

test("a toast preview cuts a long title and keeps a short one", () => {
  expect(preview("Buy milk")).toBe("Buy milk");
  const cut = preview("Paragraph ".repeat(400));
  expect(Array.from(cut).length).toBeLessThanOrEqual(80);
  expect(cut.endsWith("…")).toBe(true);
});

test("a successful write retires the failed writes it overrides", () => {
  const failed = [
    { id: "rename", kind: "update", rowId: "a", data: { title: "Bad" } },
    { id: "toggle", kind: "update", rowId: "a", data: { done: true } },
    { id: "both", kind: "update", rowId: "a", data: { title: "X", done: true } },
    { id: "other", kind: "update", rowId: "b", data: { title: "Bad" } },
    { id: "delete", kind: "delete", rowId: "a", data: {} },
  ];
  // A rename replaces only the failed renames of the same todo.
  expect(supersededWrites(failed, "a", ["title"])).toEqual(["rename"]);
  expect(supersededWrites(failed, "a", ["done"])).toEqual(["toggle"]);
  // After a delete no write to the todo can be retried.
  expect(supersededWrites(failed, "a", null)).toEqual(["rename", "toggle", "both", "delete"]);
});
