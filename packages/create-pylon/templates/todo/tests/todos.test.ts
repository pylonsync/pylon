import { expect, test } from "bun:test";
import {
  countTodos,
  filterTodos,
  isOffline,
  isQueued,
  pendingNotice,
  SLOW_MS,
  sortTodos,
  replacedFailures,
  replacedQueued,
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

const at = (id: string, kind: string, createdAt: number, data: Record<string, unknown> = {}, rowId = "a"): OutboxWrite => ({
  id,
  kind,
  rowId,
  createdAt,
  data,
});

test("a later write of the same fields replaces a failed write, queued or failed", () => {
  const failed = [
    at("rename", "update", 1, { title: "Bad" }),
    at("toggle", "update", 2, { done: true }),
    at("both", "update", 3, { title: "X", done: true }),
    at("other", "update", 4, { title: "Bad" }, "b"),
    at("rename-2", "update", 5, { title: "Also bad" }),
  ];
  // A later write of the same fields replaces an earlier failed one; the
  // latest failed write of a field stays.
  expect(replacedFailures({ pending: [], failed })).toEqual(["rename", "toggle"]);
  // A queued rename made later replaces the failed renames as soon as it is queued.
  expect(replacedFailures({ pending: [at("queued", "update", 6, { title: "Good" })], failed })).toEqual([
    "rename",
    "toggle",
    "rename-2",
  ]);
  // After a delete no write to the todo can be retried.
  expect(replacedFailures({ pending: [at("delete", "delete", 7)], failed })).toEqual([
    "rename",
    "toggle",
    "both",
    "rename-2",
  ]);
});

test("an earlier write does not replace a later failed one", () => {
  // Two quick toggles: the server applies the first and refuses the second.
  const failed = [at("second", "update", 2, { done: false })];
  expect(replacedFailures({ pending: [at("first", "update", 1, { done: true })], failed })).toEqual([]);
  // A retried write keeps its first time, so it stays behind a later write.
  expect(replacedFailures({ pending: [at("retry", "update", 1, { done: true })], failed })).toEqual([]);
});

test("the outbox alone decides, so the rule holds after a reload", () => {
  const outbox = {
    pending: [at("queued", "update", 2, { title: "New" })],
    failed: [at("old", "update", 1, { title: "Old" })],
  };
  expect(replacedFailures(outbox)).toEqual(["old"]);
});

test("a new write records only the earlier queued writes it replaces", () => {
  const pending = [
    at("rename", "update", 1, { title: "A" }),
    at("toggle", "update", 2, { done: true }),
    at("other", "update", 3, { title: "B" }, "b"),
    at("insert", "insert", 4, { title: "C", done: false }),
  ];
  expect(replacedQueued(pending, "a", ["title"])).toEqual(["rename"]);
  expect(replacedQueued(pending, "a", null)).toEqual(["rename", "toggle"]);
  expect(replacedQueued(pending, "c", ["title"])).toEqual([]);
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
