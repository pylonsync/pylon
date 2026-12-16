import { afterEach, expect, test } from "bun:test";
import { cleanup, render, screen } from "@testing-library/react";
import { OutboxNotice } from "../components/outbox-notice";
import { SLOW_MS, type OutboxWrite, type Todo } from "../lib/todos";

afterEach(cleanup);

const todos: Todo[] = [
  { id: "a", title: "Buy milk", done: false },
  { id: "b", title: "Call Sam", done: true },
];
const props = { todos, onRetry: () => {}, onDismiss: () => {} };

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

test("a write online gets no notice until it waits SLOW_MS", () => {
  const pending: OutboxWrite[] = [{ id: "op1", kind: "update", rowId: "a", createdAt: Date.now() }];
  const { rerender } = render(<OutboxNotice {...props} pending={pending} failed={[]} offline={false} />);
  expect(screen.queryByText(/not synced/)).toBeNull();

  const old: OutboxWrite[] = [{ ...pending[0], createdAt: Date.now() - SLOW_MS - 1 }];
  rerender(<OutboxNotice {...props} pending={old} failed={[]} offline={false} />);
  expect(screen.getByText("1 change is not synced")).toBeDefined();
  expect(screen.getByText("The server has not confirmed the changes.")).toBeDefined();
});

test("a write offline gets the notice at once", () => {
  const pending: OutboxWrite[] = [{ id: "op1", kind: "update", rowId: "a", createdAt: Date.now() }];
  render(<OutboxNotice {...props} pending={pending} failed={[]} offline />);
  expect(screen.getByText("1 change is not synced")).toBeDefined();
  expect(screen.getByText("The changes sync when the connection comes back.")).toBeDefined();
});
