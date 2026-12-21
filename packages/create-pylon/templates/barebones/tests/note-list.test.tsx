import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { NoteList } from "../components/note-list";
import type { NoteRow } from "../lib/notes";

afterEach(cleanup);

const now = new Date("2026-03-12T15:30:00Z");
const notes: NoteRow[] = [
  { id: "a", title: "Groceries", body: "Milk", pinned: false, updatedAt: "2026-03-12T15:28:00Z" },
  { id: "b", title: "", body: "Pinned thought", pinned: true, updatedAt: "2026-03-12T15:00:00Z" },
];

function show(props: Partial<Parameters<typeof NoteList>[0]> = {}) {
  const onQueryChange = mock((_q: string) => {});
  const onCreate = mock(() => {});
  render(
    <NoteList
      notes={notes}
      selectedId="a"
      loading={false}
      now={now}
      query=""
      onQueryChange={onQueryChange}
      onCreate={onCreate}
      {...props}
    />,
  );
  return { onQueryChange, onCreate };
}

test("shows a Pinned group and a Notes group, and marks the open note", () => {
  show();
  const pinned = screen.getByRole("region", { name: "Pinned" });
  const rest = screen.getByRole("region", { name: "Notes" });
  expect(within(pinned).getByRole("link").textContent).toContain("Untitled");
  const open = within(rest).getByRole("link");
  expect(open.textContent).toContain("Groceries");
  expect(open.getAttribute("aria-current")).toBe("page");
  expect(open.getAttribute("href")).toBe("/notes/a");
});

test("leaves out the Pinned group when no note is pinned", () => {
  show({ notes: [notes[0]] });
  expect(screen.queryByRole("region", { name: "Pinned" })).toBeNull();
});

test("a search with no match says so, and Clear empties the search", () => {
  const { onQueryChange } = show({ query: "zebra" });
  expect(screen.getByText("No notes match “zebra”.")).toBeDefined();
  expect(screen.queryByRole("link")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Clear" }));
  expect(onQueryChange).toHaveBeenCalledWith("");
});

test("no notes at all shows the empty state with Create a note", () => {
  const { onCreate } = show({ notes: [] });
  fireEvent.click(screen.getByRole("button", { name: "Create a note" }));
  expect(onCreate).toHaveBeenCalledTimes(1);
});

test("shows skeleton rows until the first sync", () => {
  show({ notes: [], loading: true });
  expect(screen.queryByRole("button", { name: "Create a note" })).toBeNull();
  expect(screen.queryByRole("link")).toBeNull();
});
