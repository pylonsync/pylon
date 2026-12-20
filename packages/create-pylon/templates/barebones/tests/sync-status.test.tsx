import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SyncStatus } from "../components/sync-status";
import { replacedFailures, replacedQueued, saveWrites } from "../lib/outbox";
import { syncLabel, unsentLabel } from "../lib/sync-label";

afterEach(cleanup);

test("syncLabel names each connection state", () => {
  expect(syncLabel("connected", true)).toEqual({ label: "Live", state: "live" });
  expect(syncLabel("reconnecting", true)).toEqual({ label: "Reconnecting…", state: "connecting" });
  expect(syncLabel("connecting", true)).toEqual({ label: "Connecting…", state: "connecting" });
  expect(syncLabel("offline", true)).toEqual({ label: "Offline", state: "offline" });
});

test("with no network the status is Offline, also while the engine retries", () => {
  expect(syncLabel("reconnecting", false).label).toBe("Offline");
  expect(syncLabel("connected", false).label).toBe("Offline");
});

test("unsentLabel counts the changes", () => {
  expect(unsentLabel(0)).toBeNull();
  expect(unsentLabel(1)).toBe("1 change not sent");
  expect(unsentLabel(3)).toBe("3 changes not sent");
});

const noop = () => {};

test("SyncStatus shows the label and the unsent count", () => {
  render(
    <SyncStatus
      status="reconnecting"
      online={false}
      pending={[
        { id: "w1", kind: "update" },
        { id: "w2", kind: "insert" },
      ]}
      failed={[]}
      notes={[]}
      onRetry={noop}
      onDismiss={noop}
    />,
  );
  expect(screen.getByRole("status").textContent).toBe("Offline · 2 changes not sent");
  expect(screen.queryByRole("button")).toBeNull();
});

test("a refused change opens a list with Retry and Dismiss", () => {
  const onRetry = mock(noop);
  const onDismiss = mock(noop);
  render(
    <SyncStatus
      status="connected"
      online
      pending={[]}
      failed={[{ id: "w9", kind: "update", rowId: "n1", data: { body: "Old" }, error: "The policy denied the update." }]}
      notes={[{ id: "n1", title: "Plan", body: "New", pinned: false }]}
      onRetry={onRetry}
      onDismiss={onDismiss}
    />,
  );
  expect(screen.getByRole("status").textContent).toBe("Live");
  fireEvent.click(screen.getByRole("button", { name: "1 change refused" }));
  expect(screen.getByText("The policy denied the update.")).toBeDefined();
  // The list names the note the change was for.
  expect(screen.getByText("Change to “Plan”")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledWith("w9");
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(onDismiss).toHaveBeenCalledWith("w9");
});

const update = (id: string, createdAt: number, data: Record<string, unknown>, rowId = "n1") => ({
  id,
  kind: "update",
  rowId,
  createdAt,
  data: { ...data, updatedAt: `t${createdAt}` },
});

test("a refused write is replaced by a later write of the same fields, queued or refused", () => {
  const failed = [
    update("old-body", 1, { body: "Old" }),
    update("old-title", 2, { title: "Old" }),
    update("pin", 3, { pinned: true }),
    update("other-note", 4, { body: "Old" }, "n2"),
    update("new-body", 5, { body: "New" }),
  ];
  const pending = [update("newer-pin", 6, { pinned: false })];
  // The later refused body write replaces the earlier one and stays itself.
  expect(replacedFailures({ pending, failed })).toEqual(["old-body", "pin"]);
});

test("a queued write replaces a refused one as soon as it is queued", () => {
  const failed = [update("refused", 1, { body: "Old" })];
  const pending = [update("queued", 2, { body: "New" })];
  expect(replacedFailures({ pending, failed })).toEqual(["refused"]);
  // An earlier queued write does not replace a later refused one.
  expect(replacedFailures({ pending: [update("q", 0, { body: "Older" })], failed })).toEqual([]);
});

test("a refused write of two fields stays when a later write sets one of them", () => {
  const failed = [update("both", 1, { title: "A", body: "B" })];
  expect(replacedFailures({ pending: [update("body", 2, { body: "C" })], failed })).toEqual([]);
});

test("a save makes one write per field", () => {
  expect(saveWrites({ title: "A", body: "B" }, "t1")).toEqual([
    { title: "A", updatedAt: "t1" },
    { body: "B", updatedAt: "t1" },
  ]);
});

test("a new write records the earlier queued writes of its fields on the same note", () => {
  const pending = [
    update("body", 1, { body: "Old" }),
    update("title", 2, { title: "Old" }),
    update("other-note", 3, { body: "Old" }, "n2"),
  ];
  expect(replacedQueued(pending, "n1", ["body", "updatedAt"])).toEqual(["body"]);
  expect(replacedQueued([], "n1", ["body"])).toEqual([]);
});
