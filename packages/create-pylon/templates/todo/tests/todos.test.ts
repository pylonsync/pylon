import { expect, test } from "bun:test";
import { MutationQueue } from "@pylonsync/react";
import {
  countTodos,
  filterTodos,
  isOffline,
  isQueued,
  pendingNotice,
  SLOW_MS,
  sortTodos,
  replacedFailures,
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

test("a failed write that a later write replaces goes; the latest failed write stays", () => {
  const failed: OutboxWrite[] = [
    { id: "rename", kind: "update", rowId: "a", data: { title: "Old" }, replacedBy: "rename2" },
    { id: "toggle", kind: "update", rowId: "a", data: { done: true } },
    { id: "rename2", kind: "update", rowId: "a", data: { title: "New" } },
  ];
  expect(replacedFailures(failed)).toEqual(["rename"]);
});

test("a Retry of a failed new todo keeps the failed rename of that todo", () => {
  // Offline: a new todo, then a rename. The server rejects both, and the
  // user retries the new todo.
  const queue = new MutationQueue();
  const insert = queue.add({ entity: "Todo", row_id: "t1", kind: "insert", data: { id: "t1", title: "Milk" } });
  const rename = queue.add({ entity: "Todo", row_id: "t1", kind: "update", data: { title: "Oat milk" } });
  queue.markFailed(insert, "rejected");
  queue.markFailed(rename, "rejected");
  queue.retry(insert, undefined, undefined);
  const marks = queue.replacements();
  const failed: OutboxWrite[] = queue.failed().map((m) => ({
    id: m.id,
    kind: m.change.kind,
    rowId: m.change.row_id,
    data: m.change.data,
    replacedBy: marks.get(m.id),
  }));
  expect(failed.map((w) => w.id)).toEqual([rename]);
  expect(replacedFailures(failed)).toEqual([]);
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
