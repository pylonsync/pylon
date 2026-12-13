// The queue reads its stored entries before it saves anything, and keeps
// them ahead of writes added while the read was out.

import { expect, test } from "bun:test";
import { MutationQueue, type MutationQueuePersistence, type PendingMutation } from "./mutation-queue";

function change(id: string) {
  return { op_id: id, entity: "A", row_id: id, kind: "delete" as const };
}

function slowStore(): {
  store: MutationQueuePersistence;
  load: (rows: PendingMutation[] | Error) => void;
  saves: PendingMutation[][];
} {
  let load!: (rows: PendingMutation[] | Error) => void;
  const saves: PendingMutation[][] = [];
  const store: MutationQueuePersistence = {
    loadAll: () =>
      new Promise((resolve, reject) => {
        load = (rows) => (rows instanceof Error ? reject(rows) : resolve(rows));
      }),
    saveAll: async (rows) => {
      saves.push(rows);
    },
  };
  return { store, load: (rows) => load(rows), saves };
}

test("a write added while the stored queue loads is saved, after the stored ones", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  // Nothing is saved before the stored queue is read.
  expect(saves).toEqual([]);
  load([{ id: "old", change: change("old"), status: "pending" }]);
  await hydration;
  await queue.saved();
  expect(queue.pending().map((m) => m.id)).toEqual(["old", "new"]);
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["old", "new"]);
});

test("an empty stored queue still saves the writes added during the read", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue();
  queue.attachPersistence(store);
  const hydration = queue.hydrate();
  queue.add(change("new"));
  load([]);
  await hydration;
  await queue.saved();
  expect(saves.at(-1)?.map((m) => m.id)).toEqual(["new"]);
});

test("a failed read leaves the stored queue alone", async () => {
  const { store, load, saves } = slowStore();
  const queue = new MutationQueue(store);
  const hydration = queue.hydrate();
  load(new Error("disk read failed"));
  await hydration;
  queue.add(change("new"));
  await queue.saved();
  expect(saves).toEqual([]);
  expect(queue.pending().map((m) => m.id)).toEqual(["new"]);
});
