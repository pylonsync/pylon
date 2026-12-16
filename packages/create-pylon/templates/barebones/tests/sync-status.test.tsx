import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SyncStatus } from "../components/sync-status";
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
      failed={[{ id: "w9", kind: "update", error: "The policy denied the update." }]}
      onRetry={onRetry}
      onDismiss={onDismiss}
    />,
  );
  expect(screen.getByRole("status").textContent).toBe("Live");
  fireEvent.click(screen.getByRole("button", { name: "1 change refused" }));
  expect(screen.getByText("The policy denied the update.")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledWith("w9");
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(onDismiss).toHaveBeenCalledWith("w9");
});
