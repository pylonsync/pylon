// Replaced writes: a queued write records which earlier writes of the same
// row it replaces, in queue order, and the record stays with the stored
// queue. An app dismisses a refused write that a later write replaced, so
// its Retry cannot put older data back.

import "fake-indexeddb/auto";
import { describe, expect, test } from "bun:test";

import { MutationQueue, type MutationQueuePersistence, type PendingMutation, toOutboxItem } from "./mutation-queue";

class MemoryQueueStore implements MutationQueuePersistence {
  rows = new Map<string, PendingMutation>();
  async saveAll(mutations: PendingMutation[]) {
    this.rows = new Map(mutations.map((m) => [m.id, structuredClone(m)]));
  }
  async loadAll() {
    return Array.from(this.rows.values(), (m) => structuredClone(m));
  }
  async saveChanges(upserts: PendingMutation[], removedIds: string[]) {
    for (const m of upserts) this.rows.set(m.id, structuredClone(m));
    for (const id of removedIds) this.rows.delete(id);
  }
}

const update = (row: string, data: Record<string, unknown>) => ({
  entity: "Note",
  row_id: row,
  kind: "update" as const,
  data,
});

async function freshQueue(disk = new MemoryQueueStore()) {
  const q = new MutationQueue(disk);
  await q.hydrate();
  return q;
}

const replacedBy = (q: MutationQueue, id: string) => {
  const m = q.get(id);
  return m ? toOutboxItem(m).replacedBy : "gone";
};

describe("replaced writes", () => {
  test("a later update of the same field replaces an earlier update, also after the later one is applied", async () => {
    const disk = new MemoryQueueStore();
    const q = await freshQueue(disk);
    const a = q.add(update("n1", { title: "A", updatedAt: "1" }));
    const other = q.add(update("n2", { title: "B", updatedAt: "1" }));
    const b = q.add(update("n1", { title: "B", updatedAt: "2" }));
    expect(replacedBy(q, a)).toBe(b);
    expect(replacedBy(q, other)).toBeUndefined();
    expect(replacedBy(q, b)).toBeUndefined();

    q.markFailed(a, "too short", "VALIDATION_FAILED");
    q.markApplied(b);
    q.clear();
    await q.saved();
    const reloaded = await freshQueue(disk);
    expect(reloaded.get(b)).toBeUndefined();
    expect(replacedBy(reloaded, a)).toBe(b);
  });

  test("an update of two fields is replaced once later updates set both", async () => {
    const q = await freshQueue();
    const both = q.add(update("n1", { title: "A", body: "a", updatedAt: "1" }));
    q.add(update("n1", { title: "B", updatedAt: "2" }));
    expect(replacedBy(q, both)).toBeUndefined();
    const body = q.add(update("n1", { body: "b", updatedAt: "3" }));
    expect(replacedBy(q, both)).toBe(body);
  });

  test("an update of another field does not replace a write", async () => {
    const q = await freshQueue();
    const title = q.add(update("n1", { title: "A" }));
    q.add(update("n1", { pinned: true }));
    expect(replacedBy(q, title)).toBeUndefined();
  });

  test("a later delete or insert replaces every earlier write; an update replaces no insert or delete", async () => {
    const q = await freshQueue();
    const insert = q.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "" } });
    const rename = q.add(update("n1", { title: "A" }));
    expect(replacedBy(q, insert)).toBeUndefined();
    const del = q.add({ entity: "Note", row_id: "n1", kind: "delete" });
    expect(replacedBy(q, insert)).toBe(del);
    expect(replacedBy(q, rename)).toBe(del);
    q.add(update("n1", { title: "B" }));
    expect(replacedBy(q, del)).toBeUndefined();
    const again = q.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "C" } });
    expect(replacedBy(q, del)).toBe(again);
  });

  test("a retried write is a new write: later than the queued writes, and not replaced", async () => {
    const q = await freshQueue();
    const a = q.add(update("n1", { title: "A" }));
    const b = q.add(update("n1", { title: "B" }));
    q.markFailed(a, "refused");
    q.markFailed(b, "refused");
    expect(replacedBy(q, a)).toBe(b);
    const again = q.retry(a, undefined, undefined);
    expect(replacedBy(q, again)).toBeUndefined();
    expect(replacedBy(q, b)).toBe(again);
  });

  test("a forwarded write queued before this tab's writes is replaced by them", async () => {
    const q = await freshQueue();
    const mine = q.add(update("n1", { title: "Mine" }));
    const at = q.get(mine)!.queuedAt! - 1;
    const forwarded = q.add(
      { ...update("n1", { title: "Theirs" }), op_id: "mut_forwarded" },
      undefined,
      undefined,
      false,
      undefined,
      undefined,
      at,
    );
    expect(q.pending().map((m) => m.id)).toEqual([forwarded, mine]);
    expect(replacedBy(q, forwarded)).toBe(mine);
    expect(replacedBy(q, mine)).toBeUndefined();
  });

  test("a stored queue without replacement records gets them when it is read", async () => {
    const disk = new MemoryQueueStore();
    // Written by an older client: two updates of one field, no records.
    for (const [id, at, title] of [
      ["mut_old_a", 10, "A"],
      ["mut_old_b", 20, "B"],
    ] as const) {
      disk.rows.set(id, {
        id,
        change: { ...update("n1", { title }), op_id: id },
        status: "failed",
        error: "refused",
        createdAt: at,
        queuedAt: at,
      });
    }
    const q = await freshQueue(disk);
    expect(replacedBy(q, "mut_old_a")).toBe("mut_old_b");
    expect(replacedBy(q, "mut_old_b")).toBeUndefined();
    await q.saved();
    expect(disk.rows.get("mut_old_a")?.replacedBy).toBe("mut_old_b");
  });

  test("the queue that reads the stored queue keeps the replacements another tab recorded", async () => {
    const disk = new MemoryQueueStore();
    const leader = await freshQueue(disk);
    // A follower's write, held by both tabs.
    const shared = leader.add(update("n1", { title: "Follower" }));
    const follower = new MutationQueue();
    follower.add({ ...leader.get(shared)!.change }, undefined, undefined, false, undefined, undefined, leader.get(shared)!.queuedAt);
    // The leader queues a later write that the follower never sees.
    // The server refuses the follower's write and applies the later one.
    const later = leader.add(update("n1", { title: "Leader" }));
    leader.markFailed(shared, "refused");
    leader.markApplied(later);
    leader.clear();
    await leader.saved();
    expect(replacedBy(follower, shared)).toBeUndefined();

    // The leader closes; the follower reads the stored queue.
    follower.attachPersistence(disk);
    await follower.hydrate();
    expect(follower.get(later)).toBeUndefined();
    expect(replacedBy(follower, shared)).toBe(later);
  });
});
