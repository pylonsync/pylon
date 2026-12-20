import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MutationQueue } from "@pylonsync/react";
import { SyncStatus } from "../components/sync-status";
import { queuedBy, replacedFailures } from "../lib/outbox";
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

const update = (id: string, data: Record<string, unknown>, rowId = "n1", replacedBy?: string) => ({
  id,
  kind: "update",
  rowId,
  data: { ...data, updatedAt: "t" },
  ...(replacedBy ? { replacedBy } : {}),
});

test("a refused write that a later write replaces goes; the latest refused write stays", () => {
  const failed = [
    update("old-body", { body: "Old" }, "n1", "new-body"),
    update("pin", { pinned: true }),
    update("new-body", { body: "New" }),
  ];
  expect(replacedFailures(failed)).toEqual(["old-body"]);
});

test("a Retry of a refused new note keeps the refused edits of that note", () => {
  // Offline: a new note, then an edit of it. The server refuses both, and
  // the user retries the new note.
  const queue = new MutationQueue();
  const insert = queue.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "" } });
  const edit = queue.add({ entity: "Note", row_id: "n1", kind: "update", data: { title: "Edited", body: "Text" } });
  queue.markFailed(insert, "refused");
  queue.markFailed(edit, "refused");
  const again = queue.retry(insert, undefined, undefined);
  const outbox = () => {
    const marks = queue.replacements();
    return queue.failed().map((m) => ({
      id: m.id,
      kind: m.change.kind,
      rowId: m.change.row_id,
      data: m.change.data,
      replacedBy: marks.get(m.id),
    }));
  };
  expect(replacedFailures(outbox())).toEqual([]);
  // Refused again: both refusals stay, each with its Retry.
  queue.markFailed(again, "refused");
  expect(outbox().map((w) => w.id).sort()).toEqual([again, edit].sort());
  expect(replacedFailures(outbox())).toEqual([]);
});

test("each save finds its own queued write, also when two saves have the same edit time", () => {
  // The outbox before each call and after it. Both writes carry the same
  // edit time: the clock repeated.
  const first = update("w1", { body: "A" });
  const second = update("w2", { body: "B" });
  expect(queuedBy(new Set(), [first], "n1")).toBe("w1");
  expect(queuedBy(new Set(["w1"]), [first, second], "n1")).toBe("w2");
  // A write of another note queued meanwhile is not this save's write.
  expect(queuedBy(new Set(["w1", "w2"]), [first, second, update("w3", { body: "C" }, "n2")], "n1")).toBeUndefined();
});
