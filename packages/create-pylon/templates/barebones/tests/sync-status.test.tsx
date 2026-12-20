import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SyncStatus } from "../components/sync-status";
import { ArrivalOrder, byNote, recordLaterWrite, replacedFailures, replacedStore, REPLACED_LIMIT, type Replaced } from "../lib/outbox";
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

const update = (id: string, data: Record<string, unknown>, rowId = "n1") => ({
  id,
  kind: "update",
  rowId,
  data: { ...data, updatedAt: "t" },
});

/** Records a new write of `fields` on note `rowId` after the writes in `outbox`. */
function write(record: Replaced, outbox: ReturnType<typeof update>[], rowId: string, fields: string[]) {
  return recordLaterWrite(record, byNote(outbox).get(rowId) ?? [], fields);
}

test("a refused write is replaced by a later write of the same fields, queued or refused", () => {
  const record: Replaced = {};
  const outbox = [
    update("old-body", { body: "Old" }),
    update("old-title", { title: "Old" }),
    update("pin", { pinned: true }),
    update("other-note", { body: "Old" }, "n2"),
  ];
  write(record, outbox, "n1", ["body", "updatedAt"]);
  write(record, outbox, "n1", ["pinned"]);
  const newBody = update("new-body", { body: "New" });
  // The later refused body write replaces the earlier one and stays itself.
  expect(replacedFailures([...outbox, newBody], record)).toEqual(["old-body", "pin"]);
});

test("the order of writes does not come from their times", () => {
  // The device clock went back between the two writes: the outbox has no
  // time to compare, and the record holds which write came later.
  const record: Replaced = {};
  const first = update("first", { body: "A" });
  write(record, [first], "n1", ["body"]);
  const second = update("second", { body: "B" });
  expect(replacedFailures([first, second], record)).toEqual(["first"]);
  // An earlier write never replaces a later one.
  expect(record.second).toBeUndefined();
});

test("a refused write of two fields goes once later writes set both fields", () => {
  const record: Replaced = {};
  const both = update("both", { title: "A", body: "B" });
  write(record, [both], "n1", ["body"]);
  expect(replacedFailures([both], record)).toEqual([]);
  write(record, [both], "n1", ["title"]);
  expect(replacedFailures([both], record)).toEqual(["both"]);
});

test("a write that arrives from another tab after a write of the same note replaces it", () => {
  const record: Replaced = {};
  const order = new ArrivalOrder();
  const old = update("old", { body: "Old" });
  const otherNote = update("other", { body: "Old" }, "n2");
  // The writes in the outbox at the start have no known order.
  expect(order.observe([old, otherNote], record)).toBe(false);
  const later = update("later", { body: "New" });
  expect(order.observe([old, otherNote, later], record)).toBe(true);
  expect(replacedFailures([old, otherNote, later], record)).toEqual(["old"]);
});

test("the record is kept in storage, shared by the tabs, and limited in size", () => {
  const data = new Map<string, string>();
  const storage = { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => void data.set(k, v) };
  const tabA = replacedStore(storage);
  const tabB = replacedStore(storage);
  tabA.update((r) => write(r, [update("w1", { body: "A" })], "n1", ["body"]));
  tabB.update((r) => write(r, [update("w2", { title: "A" })], "n1", ["title"]));
  // After a reload, a new store reads both.
  expect(replacedStore(storage).load()).toEqual({ w1: ["body"], w2: ["title"] });
  replacedStore(storage).update((r) => {
    for (let i = 0; i < REPLACED_LIMIT + 5; i++) r[`x${i}`] = ["body"];
    return true;
  });
  const kept = replacedStore(storage).load();
  expect(Object.keys(kept)).toHaveLength(REPLACED_LIMIT);
  expect(kept[`x${REPLACED_LIMIT + 4}`]).toEqual(["body"]);
  expect(kept.w1).toBeUndefined();
});
