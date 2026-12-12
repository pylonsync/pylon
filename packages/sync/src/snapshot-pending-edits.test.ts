// A server with a new change log returns existing rows at sequence zero,
// and the cursor stays at zero until a write gets a sequence. Every pull
// then repeats the same sequence-zero snapshot. Those pages must not
// replace a row that has a pending local edit. Parity with Swift
// `testRepeatedSnapshotKeepsPendingWrites`.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

function serveZeroSnapshotAndRefusePushes(): void {
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    let status = 200;
    let body: unknown = {};
    if (url.includes("/api/sync/pull")) {
      body = {
        changes: [
          { seq: 0, entity: "Todo", row_id: "a", kind: "insert", data: { id: "a", title: "server" }, timestamp: "" },
          { seq: 0, entity: "Todo", row_id: "b", kind: "insert", data: { id: "b", title: "server" }, timestamp: "" },
        ],
        cursor: { last_seq: 0 },
        has_more: false,
        snapshot: true,
        snapshot_entities: ["Todo"],
      };
    } else if (url.includes("/api/sync/push")) {
      status = 503;
      body = { error: { code: "UNAVAILABLE", message: "unavailable" } };
    }
    return {
      ok: status < 300,
      status,
      json: async () => body,
      text: async () => JSON.stringify(body),
    } as Response;
  }) as typeof fetch;
}

test("a repeated sequence-zero snapshot keeps pending edits", async () => {
  serveZeroSnapshotAndRefusePushes();
  const engine = new SyncEngine({
    baseUrl: "http://stub.invalid",
    persist: false,
    reconcileMinIntervalMs: 0,
    multiTab: false,
  });
  await engine.pull();
  expect(engine.store.get("Todo", "a")?.title).toBe("server");

  // The pushes fail with 503, so both writes stay pending.
  void engine.update("Todo", "a", { title: "draft" }).catch(() => {});
  void engine.delete("Todo", "b").catch(() => {});
  await new Promise((r) => setTimeout(r, 20));
  expect(engine.mutations.pending()).toHaveLength(2);

  await engine.pull();
  expect(engine.store.get("Todo", "a")?.title).toBe("draft");
  expect(engine.store.get("Todo", "b")).toBeNull();
  expect(engine.mutations.pending()).toHaveLength(2);
  engine.stop();
});
