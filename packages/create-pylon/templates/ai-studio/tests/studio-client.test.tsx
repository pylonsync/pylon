// The studio with a fake `@pylonsync/react`: a gallery whose rows and sync
// state the test sets, and a `callFn` the test settles by hand.
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { GenerationRow } from "../lib/studio";

const state: { rows: GenerationRow[]; synced: boolean } = { rows: [], synced: true };
const calls: { name: string; args: Record<string, unknown>; resolve: () => void }[] = [];

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: state.rows, synced: state.synced, loading: false, error: null }) },
  callFn: (name: string, args: Record<string, unknown>) =>
    new Promise<void>((resolve) => calls.push({ name, args, resolve })),
}));

const { Studio } = await import("../app/(studio)/studio-client");

const gen = (id: string, prompt: string): GenerationRow => ({
  id,
  userId: "u",
  kind: "image",
  prompt,
  status: "done",
  resultUrl: "data:image/svg+xml,<svg/>",
  demo: false,
  createdAt: new Date().toISOString(),
});

beforeEach(() => {
  state.rows = [gen("a", "First koi"), gen("b", "Second koi")];
  state.synced = true;
  calls.length = 0;
});
afterEach(cleanup);

const openCard = (prompt: string) => fireEvent.click(screen.getAllByRole("button", { name: new RegExp(prompt) })[0]);

test("an empty list before the first sync does not say the gallery is empty", () => {
  state.rows = [];
  state.synced = false;
  render(<Studio />);
  expect(screen.queryByText("No generations yet")).toBeNull();
  expect(screen.getByText("Loading your gallery…")).toBeDefined();
});

test("the confirm closes with its generation and does not move to another one", async () => {
  const view = render(<Studio />);
  openCard("First koi");
  fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  expect(await screen.findByRole("alertdialog")).toBeDefined();
  // Another tab deletes "a".
  state.rows = [gen("b", "Second koi")];
  view.rerender(<Studio />);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  openCard("Second koi");
  expect(within(await screen.findByRole("dialog")).getByText("Second koi")).toBeDefined();
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

test("a delete that finishes late does not close another generation", async () => {
  const view = render(<Studio />);
  openCard("First koi");
  fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(calls).toHaveLength(1));
  expect(calls[0]).toMatchObject({ name: "deleteGeneration", args: { id: "a" } });
  // The row leaves the gallery before the call returns, and the user opens "b".
  state.rows = [gen("b", "Second koi")];
  view.rerender(<Studio />);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  openCard("Second koi");
  expect(within(await screen.findByRole("dialog")).getByText("Second koi")).toBeDefined();
  await act(async () => calls[0].resolve());
  expect(within(screen.getByRole("dialog")).getByText("Second koi")).toBeDefined();
});

test("a replica reset that drops the generation clears the confirm, so it cannot reopen over another one", async () => {
  const view = render(<Studio />);
  openCard("First koi");
  fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  expect(await screen.findByRole("alertdialog")).toBeDefined();
  // A resync empties the replica, then pages the rows back in.
  state.rows = [];
  state.synced = false;
  view.rerender(<Studio />);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  state.rows = [gen("b", "Second koi")];
  view.rerender(<Studio />);
  openCard("Second koi");
  expect(within(await screen.findByRole("dialog")).getByText("Second koi")).toBeDefined();
  // "a" comes back in a later page.
  state.rows = [gen("a", "First koi"), gen("b", "Second koi")];
  state.synced = true;
  view.rerender(<Studio />);
  await new Promise((r) => setTimeout(r, 50));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  expect(calls).toHaveLength(0);
});
