import "fake-indexeddb/auto";
// One tab writes the stored write queue. A tab that led for a moment
// (two leaders before the election settles) finds its save refused, and
// the leader claims the queue back without losing either tab's writes.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";
import { IndexedDBMutationPersistence, IndexedDBPersistence } from "./persistence";

const engines: Array<{ engine: SyncEngine; db: IndexedDBPersistence }> = [];
const realFetch = globalThis.fetch;
afterEach(() => {
  for (const { engine, db } of engines.splice(0)) {
    engine.stop();
    // An open connection blocks other suites' deleteDatabase.
    db.connection?.close();
  }
  globalThis.fetch = realFetch;
});

function tab(name: string): SyncEngine {
  const db = new IndexedDBPersistence(name);
  const engine = new SyncEngine({
    baseUrl: "http://queue-writer.invalid",
    persistence: db,
    appName: name,
    multiTab: false,
    transport: "poll",
    pollInterval: 1e9,
  });
  engines.push({ engine, db });
  return engine;
}

test("a leader whose queue another tab claimed claims it back and keeps both tabs' writes", async () => {
  globalThis.fetch = (() => Promise.reject(new TypeError("network down"))) as unknown as typeof fetch;
  const name = `queue-writer-${crypto.randomUUID()}`;
  const first = tab(name);
  await first.start();
  const second = tab(name);
  await second.start();
  await second.insert("Note", { title: "second" });
  const started = Date.now();
  await first.insert("Note", { title: "first" });
  // Its own save was refused; it claimed the queue back a second later.
  expect(Date.now() - started).toBeGreaterThanOrEqual(900);
  const disk = new IndexedDBPersistence(name);
  await disk.open();
  const stored = await new IndexedDBMutationPersistence(disk).loadAll();
  expect(stored.map((m) => m.change.data?.title).sort()).toEqual(["first", "second"]);
  disk.connection?.close();
}, 10_000);
