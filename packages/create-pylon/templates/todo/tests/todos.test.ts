import { expect, test } from "bun:test";
import {
  countTodos,
  filterTodos,
  isOffline,
  isQueued,
  pendingNotice,
  SLOW_MS,
  sortTodos,
  supersededWrites,
  writeOutcome,
  type OutboxWrite,
  type Todo,
} from "../lib/todos";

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

test("a successful write retires the failed writes it overrides", () => {
  const failed = [
    { id: "rename", kind: "update", rowId: "a", data: { title: "Bad" } },
    { id: "toggle", kind: "update", rowId: "a", data: { done: true } },
    { id: "both", kind: "update", rowId: "a", data: { title: "X", done: true } },
    { id: "other", kind: "update", rowId: "b", data: { title: "Bad" } },
    { id: "delete", kind: "delete", rowId: "a", data: {} },
  ];
  const before = new Set(failed.map((w) => w.id));
  // A rename replaces only the failed renames of the same todo.
  expect(supersededWrites(failed, "a", ["title"], before)).toEqual(["rename"]);
  expect(supersededWrites(failed, "a", ["done"], before)).toEqual(["toggle"]);
  // After a delete no write to the todo can be retried.
  expect(supersededWrites(failed, "a", null, before)).toEqual(["rename", "toggle", "both", "delete"]);
});

test("a write retires only the failed writes made before it", () => {
  // Two quick toggles: the server applies the first and refuses the second.
  const failed = [{ id: "second", kind: "update", rowId: "a", data: { done: false } }];
  // The first toggle was made when nothing else was queued.
  expect(supersededWrites(failed, "a", ["done"], new Set())).toEqual([]);
  expect(supersededWrites(failed, "a", ["done"], new Set(["second"]))).toEqual(["second"]);
});

test("a write counts as applied only when it left the queue without failing", () => {
  const write = (id: string): OutboxWrite => ({ id, kind: "delete", rowId: "a" });
  expect(writeOutcome(["op"], { pending: [write("op")], failed: [] })).toBe("pending");
  expect(writeOutcome(["op"], { pending: [], failed: [write("op")] })).toBe("failed");
  expect(writeOutcome(["op"], { pending: [write("other")], failed: [] })).toBe("applied");
  expect(writeOutcome(["op", "op2"], { pending: [write("op2")], failed: [] })).toBe("pending");
});

test("a tab that is still connecting is not offline", () => {
  expect(isOffline(true, "connected")).toBe(false);
  // A follower tab stays "connecting" while the leader sends its writes.
  expect(isOffline(true, "connecting")).toBe(false);
  expect(isOffline(true, "reconnecting")).toBe(true);
  expect(isOffline(true, "offline")).toBe(true);
  expect(isOffline(false, "connected")).toBe(true);
});

test("the slow notice counts from when the write entered the queue, not from createdAt", () => {
  const now = 1_000_000;
  // A Retry: a new id with the first write's createdAt.
  const retried: OutboxWrite = { id: "retry", kind: "update", rowId: "a", createdAt: now - 60_000 };
  expect(pendingNotice([retried], now, false, () => now - 100)).toBeNull();
  expect(pendingNotice([retried], now, false, () => now - SLOW_MS)).toBe("slow");
  expect(pendingNotice([retried], now, true, () => now)).toBe("offline");
});
