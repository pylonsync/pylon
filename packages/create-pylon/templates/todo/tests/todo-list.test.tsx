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

const noop = {
  onToggle: () => {},
  onRename: async () => {},
  onDelete: async () => {},
  onClearDone: async () => {},
};

test("clear done skips a todo that another tab marked active while the dialog was open", async () => {
  const cleared: string[][] = [];
  const list: Todo[] = [
    { id: "a", title: "Buy milk", done: true },
    { id: "b", title: "Call Sam", done: true },
  ];
  const onClearDone = async (done: Todo[]) => {
    cleared.push(done.map((t) => t.id));
  };
  const { rerender } = render(<TodoList {...noop} todos={list} onClearDone={onClearDone} />);
  fireEvent.click(screen.getByRole("button", { name: "Clear done" }));
  await screen.findByText("Delete 2 done todos?");
  rerender(<TodoList {...noop} todos={[{ ...list[0], done: false }, list[1]]} onClearDone={onClearDone} />);
  expect(await screen.findByText("Delete 1 done todo?")).toBeDefined();
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  });
  await waitFor(() => expect(cleared).toEqual([["b"]]));
});

test("a delete that finishes late does not close an edit dialog opened since", async () => {
  let finish: () => void = () => {};
  const list: Todo[] = [
    { id: "a", title: "Buy milk", done: false },
    { id: "b", title: "Call Sam", done: false },
  ];
  let rows = list;
  let rerenderList: (rows: Todo[]) => void = () => {};
  const onDelete = (todo: Todo) => {
    // db.delete removes the row at once.
    rows = rows.filter((t) => t.id !== todo.id);
    rerenderList(rows);
    return new Promise<void>((resolve) => {
      finish = resolve;
    });
  };
  const { rerender } = render(<TodoList {...noop} todos={rows} onDelete={onDelete} />);
  rerenderList = (next) => rerender(<TodoList {...noop} todos={next} onDelete={onDelete} />);

  fireEvent.click(screen.getAllByRole("button", { name: /Actions for Buy milk/ })[0]);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
  await act(async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  });
  // The delete is in flight. The dialog stays open, so a refusal can be retried.
  expect(screen.getByRole("alertdialog")).toBeDefined();
  await act(async () => finish());
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());

  fireEvent.click(screen.getAllByRole("button", { name: /Actions for Call Sam/ })[0]);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }));
  expect(await screen.findByRole("dialog")).toBeDefined();
});

test("a refused rename keeps the draft and leaves no unhandled rejection", async () => {
  const onRename = async () => {
    throw new Error("POLICY_DENIED");
  };
  render(<TodoList {...noop} todos={[{ id: "a", title: "Buy milk", done: false }]} onRename={onRename} />);
  fireEvent.click(screen.getAllByRole("button", { name: /Actions for Buy milk/ })[0]);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }));
  const input = (await screen.findByLabelText("Title")) as HTMLInputElement;
  fireEvent.change(input, { target: { value: "Buy oat milk" } });
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
  });
  expect(screen.getByRole("dialog")).toBeDefined();
  expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Buy oat milk");
  expect(screen.getByRole("button", { name: "Save" })).toBeDefined();
});

test("a rename in another tab does not enable Save in an open edit dialog", async () => {
  const list: Todo[] = [{ id: "a", title: "Buy milk", done: false }];
  const { rerender } = render(<TodoList {...noop} todos={list} />);
  fireEvent.click(screen.getAllByRole("button", { name: /Actions for Buy milk/ })[0]);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }));
  await screen.findByLabelText("Title");
  rerender(<TodoList {...noop} todos={[{ ...list[0], title: "Buy oat milk" }]} />);
  // The person has not typed, so the input follows the saved title.
  expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Buy oat milk");
  expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
});

test("Escape does not close Clear done while the delete runs", async () => {
  let finish: () => void = () => {};
  const cleared: string[][] = [];
  const onClearDone = (done: Todo[]) => {
    cleared.push(done.map((t) => t.id));
    return new Promise<void>((resolve) => {
      finish = resolve;
    });
  };
  const list: Todo[] = [{ id: "a", title: "Buy milk", done: true }];
  const { rerender } = render(<TodoList {...noop} todos={list} onClearDone={onClearDone} />);
  fireEvent.click(screen.getByRole("button", { name: "Clear done" }));
  await act(async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  });
  fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape" });
  // Two other todos become done while the first delete runs.
  const more: Todo[] = [
    { id: "b", title: "Call Sam", done: true },
    { id: "c", title: "Pay rent", done: true },
  ];
  rerender(<TodoList {...noop} todos={more} onClearDone={onClearDone} />);
  expect(screen.getByRole("alertdialog")).toBeDefined();
  expect(screen.getByText("Delete 1 done todo?")).toBeDefined();
  await act(async () => finish());
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());

  // A new Clear done counts the todos that are done now.
  fireEvent.click(screen.getByRole("button", { name: "Clear done" }));
  expect(await screen.findByText("Delete 2 done todos?")).toBeDefined();
  expect(cleared).toEqual([["a"]]);
});
