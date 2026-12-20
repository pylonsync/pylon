import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SyncStatus } from "../components/sync-status";
import { queuedBy } from "../lib/outbox";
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
      onDiscard={noop}
    />,
  );
  expect(screen.getByRole("status").textContent).toBe("Offline · 2 changes not sent");
  expect(screen.queryByRole("button")).toBeNull();
});

test("a refused change opens a list with Retry and Discard", () => {
  const onRetry = mock(noop);
  const onDiscard = mock(noop);
  render(
    <SyncStatus
      status="connected"
      online
      pending={[]}
      failed={[{ id: "w9", kind: "update", rowId: "n1", data: { body: "Old" }, error: "The policy denied the update." }]}
      notes={[{ id: "n1", title: "Plan", body: "New", pinned: false }]}
      onRetry={onRetry}
      onDiscard={onDiscard}
    />,
  );
  expect(screen.getByRole("status").textContent).toBe("Live");
  fireEvent.click(screen.getByRole("button", { name: "1 change refused" }));
  expect(screen.getByText("The policy denied the update.")).toBeDefined();
  // The list names the note the change was for.
  expect(screen.getByText("Change to “Plan”")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledWith("w9");
  fireEvent.click(screen.getByRole("button", { name: "Discard" }));
  expect(onDiscard).toHaveBeenCalledWith("w9");
});

const update = (id: string, data: Record<string, unknown>, rowId = "n1") => ({
  id,
  kind: "update",
  rowId,
  data: { ...data, updatedAt: "t" },
});

test("two refused changes to the same note each keep Retry and Discard", () => {
  render(
    <SyncStatus
      status="connected"
      online
      pending={[]}
      failed={[update("old", { body: "Old" }), update("new", { body: "New" })]}
      notes={[{ id: "n1", title: "Plan", body: "New", pinned: false }]}
      onRetry={noop}
      onDiscard={noop}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "2 changes refused" }));
  // Each names the text it sends, so the two can be told apart.
  expect(screen.getByText("Text: “Old”")).toBeDefined();
  expect(screen.getByText("Text: “New”")).toBeDefined();
  expect(screen.getAllByRole("button", { name: "Retry" })).toHaveLength(2);
  expect(screen.getAllByRole("button", { name: "Discard" })).toHaveLength(2);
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
