import { afterEach, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { TodoComposer } from "../components/todo-composer";
import { TodoList } from "../components/todo-list";
import type { Todo } from "../lib/todos";

afterEach(cleanup);

// The components take data as props and report changes through callbacks, so
// these tests need no mocks. `app/(app)/todo-app.tsx` owns `db`.

const todos: Todo[] = [
  { id: "a", title: "Buy milk", done: false },
  { id: "b", title: "Call Sam", done: true },
];

function renderList(overrides: Partial<Parameters<typeof TodoList>[0]> = {}) {
  return render(
    <TodoList
      todos={todos}
      onToggle={() => {}}
      onRename={async () => {}}
      onDelete={async () => {}}
      onClearDone={async () => {}}
      {...overrides}
    />,
  );
}

test("a refused add puts the text back in the input", async () => {
  let refuse: (err: Error) => void = () => {};
  render(
    <TodoComposer
      onAdd={() =>
        new Promise<void>((_, reject) => {
          refuse = reject;
        })
      }
    />,
  );
  const input = screen.getByLabelText("Todo") as HTMLInputElement;
  fireEvent.change(input, { target: { value: "Buy milk" } });
  await act(async () => {
    fireEvent.submit(input.closest("form")!);
  });
  expect(input.value).toBe("");
  await act(async () => refuse(new Error("POLICY_DENIED")));
  expect(input.value).toBe("Buy milk");
});

test("each tab shows its count", () => {
  renderList();
  expect(screen.getByRole("tab", { name: /All\s*2/ })).toBeDefined();
  expect(screen.getByRole("tab", { name: /Active\s*1/ })).toBeDefined();
  expect(screen.getByRole("tab", { name: /Done\s*1/ })).toBeDefined();
});

test("the checkbox reports the new state", () => {
  const toggled: Array<[string, boolean]> = [];
  renderList({ onToggle: (todo, done) => toggled.push([todo.id, done]) });
  fireEvent.click(screen.getByRole("checkbox", { name: "Mark Buy milk as done" }));
  expect(toggled).toEqual([["a", true]]);
});

test("clear done asks first, then deletes the done todos", async () => {
  const cleared: string[][] = [];
  renderList({
    onClearDone: async (done) => {
      cleared.push(done.map((t) => t.id));
    },
  });
  fireEvent.click(screen.getByRole("button", { name: "Clear done" }));
  expect(cleared).toEqual([]);
  const confirm = await screen.findByRole("button", { name: "Delete" });
  await act(async () => {
    fireEvent.click(confirm);
  });
  await waitFor(() => expect(cleared).toEqual([["b"]]));
});
