import { expect, test } from "bun:test";
import {
  countTodos,
  filterTodos,
  isOffline,
  isQueued,
  pendingNotice,
  SLOW_MS,
  sortTodos,
  ArrivalOrder,
  byTodo,
  recordLaterWrite,
  replacedFailures,
  replacedStore,
  REPLACED_LIMIT,
  type OutboxWrite,
  type Replaced,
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

const w = (id: string, kind: string, data: Record<string, unknown> = {}, rowId = "a"): OutboxWrite => ({
  id,
  kind,
  rowId,
  data,
});

/** Records a new write to `rowId` (`fields`, or null for a delete) after the writes in `outbox`. */
const later = (record: Replaced, outbox: OutboxWrite[], rowId: string, fields: string[] | null) =>
  recordLaterWrite(record, byTodo(outbox).get(rowId) ?? [], fields);

test("a later write of the same fields replaces a failed write, queued or failed", () => {
  const record: Replaced = {};
  const outbox = [
    w("rename", "update", { title: "Bad" }),
    w("toggle", "update", { done: true }),
    w("both", "update", { title: "X", done: true }),
    w("other", "update", { title: "Bad" }, "b"),
  ];
  later(record, outbox, "a", ["title"]);
  const rename2 = w("rename-2", "update", { title: "Also bad" });
  // The rename replaces the earlier rename; "both" keeps its other field.
  expect(replacedFailures([...outbox, rename2], record)).toEqual(["rename"]);
  later(record, [...outbox, rename2], "a", ["done"]);
  expect(replacedFailures([...outbox, rename2], record)).toEqual(["rename", "toggle", "both"]);
  // The latest failed rename stays.
  expect(record["rename-2"]).toBeUndefined();
});

test("after a delete no earlier write to the todo can be retried", () => {
  const record: Replaced = {};
  const outbox = [w("rename", "update", { title: "Bad" }), w("delete", "delete"), w("insert", "insert", { title: "A" })];
  later(record, outbox, "a", null);
  expect(replacedFailures(outbox, record)).toEqual(["rename", "delete"]);
});

test("the order of writes does not depend on the device clock", () => {
  // Equal or decreasing `createdAt` (the clock went back): the record holds
  // which write came later, and the times are not read.
  const record: Replaced = {};
  const first: OutboxWrite = { ...w("first", "update", { title: "A" }), createdAt: 5 };
  later(record, [first], "a", ["title"]);
  const second: OutboxWrite = { ...w("second", "update", { title: "B" }), createdAt: 1 };
  expect(replacedFailures([first, second], record)).toEqual(["first"]);
  const third: OutboxWrite = { ...w("third", "update", { title: "C" }), createdAt: 1 };
  later(record, [first, second], "a", ["title"]);
  expect(replacedFailures([first, second, third], record)).toEqual(["first", "second"]);
});

test("a write compares only with the writes to its own todo", () => {
  const record: Replaced = {};
  const outbox = Array.from({ length: 4000 }, (_, i) => w(`u${i}`, "update", { done: true }, `t${i}`));
  const index = byTodo(outbox);
  expect(index.get("t7")).toEqual([outbox[7]]);
  expect(recordLaterWrite(record, index.get("t7") ?? [], null)).toBe(true);
  expect(Object.keys(record)).toEqual(["u7"]);
});

test("a write that arrives from another tab after a write to the same todo replaces it", () => {
  const record: Replaced = {};
  const order = new ArrivalOrder();
  const old = w("old", "update", { title: "Old" });
  // The writes in the outbox at the start have no known order.
  expect(order.observe([old], record)).toBe(false);
  const del = w("del", "delete", {}, "a");
  expect(order.observe([old, del], record)).toBe(true);
  expect(replacedFailures([old, del], record)).toEqual(["old"]);
});

test("the record is kept in storage, shared by the tabs, and limited in size", () => {
  const data = new Map<string, string>();
  const storage = { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => void data.set(k, v) };
  replacedStore(storage).update((r) => later(r, [w("w1", "update", { title: "A" })], "a", ["title"]));
  replacedStore(storage).update((r) => later(r, [w("w2", "update", { done: true })], "a", null));
  expect(replacedStore(storage).load()).toEqual({ w1: ["title"], w2: ["*"] });
  replacedStore(storage).update((r) => {
    for (let i = 0; i < REPLACED_LIMIT + 5; i++) r[`x${i}`] = ["title"];
    return true;
  });
  const kept = replacedStore(storage).load();
  expect(Object.keys(kept)).toHaveLength(REPLACED_LIMIT);
  expect(kept.w1).toBeUndefined();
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
