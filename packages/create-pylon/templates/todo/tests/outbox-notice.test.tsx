import { afterEach, expect, setSystemTime, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { OutboxNotice } from "../components/outbox-notice";
import { SLOW_MS, type OutboxWrite, type Todo } from "../lib/todos";

afterEach(() => {
  cleanup();
  setSystemTime();
});

const todos: Todo[] = [
  { id: "a", title: "Buy milk", done: false },
  { id: "b", title: "Call Sam", done: true },
];
const props = { todos, onRetry: () => {}, onDiscard: () => {} };

test("each failed write names what it tried to do and the todo", () => {
  const failed: OutboxWrite[] = [
    { id: "op1", kind: "delete", rowId: "a", data: {}, error: "Denied" },
    { id: "op2", kind: "update", rowId: "b", data: { title: "Call Sam today" }, error: "Denied" },
    { id: "op3", kind: "update", rowId: "b", data: { done: true }, error: "Denied" },
  ];
  render(<OutboxNotice {...props} pending={[]} failed={failed} offline={false} />);
  expect(screen.getByText("The server did not delete the todo")).toBeDefined();
  expect(screen.getByText("“Buy milk”")).toBeDefined();
  expect(screen.getByText("The server did not rename the todo")).toBeDefined();
  expect(screen.getByText("“Call Sam today”")).toBeDefined();
  expect(screen.getByText("The server did not mark the todo as done")).toBeDefined();
});

test("each failed write keeps Retry and Discard, also two writes of one todo", () => {
  const retried: string[] = [];
  const discarded: string[] = [];
  const failed: OutboxWrite[] = [
    { id: "old", kind: "update", rowId: "a", data: { title: "Old" }, error: "Denied" },
    { id: "new", kind: "update", rowId: "a", data: { title: "New" }, error: "Denied" },
  ];
  render(
    <OutboxNotice
      {...props}
      pending={[]}
      failed={failed}
      offline={false}
      onRetry={(id) => retried.push(id)}
      onDiscard={(id) => discarded.push(id)}
    />,
  );
  const retry = screen.getAllByRole("button", { name: "Retry" });
  const discard = screen.getAllByRole("button", { name: "Discard" });
  expect(retry).toHaveLength(2);
  expect(screen.getAllByText("Retry sends this name again. It replaces a later rename.")).toHaveLength(2);
  expect(discard).toHaveLength(2);
  fireEvent.click(retry[1]!);
  fireEvent.click(discard[0]!);
  expect(retried).toEqual(["new"]);
  expect(discarded).toEqual(["old"]);
});

test("the Retry text names what Retry replaces for each kind of write", () => {
  const failed: OutboxWrite[] = [
    { id: "w1", kind: "update", rowId: "a", data: { done: true }, error: "Denied" },
    { id: "w2", kind: "insert", rowId: "b", data: { title: "New" }, error: "Denied" },
    { id: "w3", kind: "delete", rowId: "c", error: "Denied" },
  ];
  render(<OutboxNotice {...props} pending={[]} failed={failed} offline={false} />);
  expect(screen.getByText("Retry sends this change again. It replaces a later change to done or active.")).toBeTruthy();
  expect(screen.getByText("Retry adds the todo again.")).toBeTruthy();
  expect(screen.getByText("Retry deletes the todo again.")).toBeTruthy();
});

test("a write online gets no notice until it waits SLOW_MS", () => {
  const start = Date.now();
  setSystemTime(start);
  const pending: OutboxWrite[] = [{ id: "op1", kind: "update", rowId: "a", createdAt: start }];
  const { rerender } = render(<OutboxNotice {...props} pending={pending} failed={[]} offline={false} />);
  expect(screen.queryByText(/not synced/)).toBeNull();

  setSystemTime(start + SLOW_MS + 1);
  rerender(<OutboxNotice {...props} pending={[...pending]} failed={[]} offline={false} />);
  expect(screen.getByText("1 change is not synced")).toBeDefined();
  expect(screen.getByText("The server has not confirmed the changes.")).toBeDefined();
});

test("a retried write gets no slow notice at once, though its createdAt is old", () => {
  // A Retry queues a new id and keeps the first write's createdAt.
  const pending: OutboxWrite[] = [
    { id: "retry", kind: "update", rowId: "a", createdAt: Date.now() - 60_000 },
  ];
  render(<OutboxNotice {...props} pending={pending} failed={[]} offline={false} />);
  expect(screen.queryByText(/not synced/)).toBeNull();
});

test("a write offline gets the notice at once", () => {
  const pending: OutboxWrite[] = [{ id: "op1", kind: "update", rowId: "a", createdAt: Date.now() }];
  render(<OutboxNotice {...props} pending={pending} failed={[]} offline />);
  expect(screen.getByText("1 change is not synced")).toBeDefined();
  expect(screen.getByText("The changes sync when the connection comes back.")).toBeDefined();
});

test("the slow notice shows when its time passes between the render and the timer setup", async () => {
  // The render reads the clock before SLOW_MS, the effect after it.
  const start = 1_000_000;
  let calls = 0;
  const realNow = Date.now;
  Date.now = () => (calls++ < 2 ? start : start + SLOW_MS + 1);
  try {
    const pending: OutboxWrite[] = [{ id: "op1", kind: "update", rowId: "a", createdAt: start }];
    render(<OutboxNotice {...props} pending={pending} failed={[]} offline={false} />);
    await act(() => new Promise((r) => setTimeout(r, 0)));
    expect(screen.getByText("1 change is not synced")).toBeDefined();
  } finally {
    Date.now = realNow;
  }
});
