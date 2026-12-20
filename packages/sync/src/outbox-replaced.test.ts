// Replaced writes (`OutboxItem.replacedBy`). The invariant the queue keeps:
// an unapplied queued write X is replaced iff the later writes of its row,
// made by the same owner, that are still queued or that the server applied
// while X was queued, cover all of X. "Later" is the order in which writes
// reach the queue that stores them. An app dismisses a refused write that a
// later write replaced, so its Retry cannot put older data back.

import "fake-indexeddb/auto";
import { describe, expect, test } from "bun:test";

import { MutationQueue, type MutationQueuePersistence, type PendingMutation } from "./mutation-queue";
import type { ClientChange } from "./index";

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

const replacedBy = (q: MutationQueue, id: string) => (q.get(id) ? q.replacements().get(id) : "gone");

/** A forwarded write: what a follower tab sends the leader. */
const forward = (q: MutationQueue, from: MutationQueue, id: string) => {
  const m = from.get(id)!;
  return q.add({ ...m.change }, undefined, m.owner, false, m.createdAt, undefined, m.queuedAt);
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

  test("a later delete replaces every earlier write; a later insert replaces an insert or delete; an update replaces neither", async () => {
    const q = await freshQueue();
    const insert = q.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "" } });
    const rename = q.add(update("n1", { title: "A" }));
    expect(replacedBy(q, insert)).toBeUndefined();
    const del = q.add({ entity: "Note", row_id: "n1", kind: "delete" });
    expect(replacedBy(q, insert)).toBe(del);
    expect(replacedBy(q, rename)).toBe(del);
    const after = q.add(update("n1", { title: "B" }));
    expect(replacedBy(q, del)).toBeUndefined();
    const again = q.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "C" } });
    expect(replacedBy(q, del)).toBe(again);
    expect(replacedBy(q, after)).toBeUndefined();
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

  test("a retried insert does not replace the later refused updates of its row", async () => {
    // Offline: a new note, then an edit of it. The server refuses both.
    const q = await freshQueue();
    const insert = q.add({ entity: "Note", row_id: "n1", kind: "insert", data: { id: "n1", title: "" } });
    const edit = q.add(update("n1", { title: "Edited", body: "text" }));
    q.markFailed(insert, "refused");
    q.markFailed(edit, "refused");
    const again = q.retry(insert, undefined, undefined);
    expect(replacedBy(q, edit)).toBeUndefined();
    expect(replacedBy(q, again)).toBeUndefined();
    // Refused again: the edit still is not replaced, so its Retry stays.
    q.markFailed(again, "refused");
    expect(replacedBy(q, edit)).toBeUndefined();
  });

  test("a forwarded write is later than the writes the queue holds when it arrives, whatever its queue time", async () => {
    // The leader holds a refused rename. The device clock moved back, and
    // a follower tab queues a newer rename with an earlier queue time.
    const q = await freshQueue();
    const mine = q.add(update("n1", { title: "Mine" }));
    q.markFailed(mine, "refused");
    const follower = new MutationQueue();
    const theirs = follower.add(
      update("n1", { title: "Theirs" }),
      undefined,
      undefined,
      false,
      undefined,
      undefined,
      q.get(mine)!.queuedAt! - 1000,
    );
    forward(q, follower, theirs);
    expect(replacedBy(q, mine)).toBe(theirs);
    expect(replacedBy(q, theirs)).toBeUndefined();
  });

  test("a write of another owner replaces nothing, also after it is discarded or applied", async () => {
    const disk = new MemoryQueueStore();
    const q = await freshQueue(disk);
    const bs = q.add(update("n1", { title: "B's" }), undefined, "user-b");
    q.markFailed(bs, "refused");
    const follower = new MutationQueue();
    const as = follower.add(update("n1", { title: "A's" }), undefined, "user-a");
    forward(q, follower, as);
    expect(replacedBy(q, bs)).toBeUndefined();
    const unknown = q.add(update("n1", { title: "owner not known yet" }), undefined, undefined, true);
    expect(replacedBy(q, bs)).toBeUndefined();
    q.discard(as);
    q.markApplied(unknown);
    q.clear();
    await q.saved();
    expect(replacedBy(q, bs)).toBeUndefined();
    expect(replacedBy(await freshQueue(disk), bs)).toBeUndefined();
  });

  test("an update replaces only the fields it sends", async () => {
    const q = await freshQueue();
    const title = q.add(update("n1", { title: "A" }));
    const later = q.add(update("n1", { title: undefined, body: "new" }));
    expect(replacedBy(q, title)).toBeUndefined();
    q.markFailed(title, "refused");
    q.markApplied(later);
    q.clear();
    expect(replacedBy(q, title)).toBeUndefined();
  });

  test("a stored queue of an older client gets write orders, and its stored records are dropped", async () => {
    const disk = new MemoryQueueStore();
    // Written by an older client: two updates of one field, and a record
    // that a later insert replaced an update (not a rule any more).
    for (const [id, at, title, by] of [
      ["mut_old_a", 10, "A", undefined],
      ["mut_old_b", 20, "B", "mut_gone_insert"],
    ] as const) {
      disk.rows.set(id, {
        id,
        change: { ...update("n1", { title }), op_id: id },
        status: "failed",
        error: "refused",
        createdAt: at,
        queuedAt: at,
        ...(by ? { replacedBy: by } : {}),
      });
    }
    const q = await freshQueue(disk);
    expect(replacedBy(q, "mut_old_a")).toBe("mut_old_b");
    expect(replacedBy(q, "mut_old_b")).toBeUndefined();
    const later = q.add(update("n1", { title: "C" }));
    expect(q.get(later)!.writeOrder!).toBeGreaterThan(q.get("mut_old_b")!.writeOrder!);
    await q.saved();
    expect(disk.rows.get("mut_old_b")?.replacedBy).toBeUndefined();
    expect(disk.rows.get("mut_old_a")!.writeOrder!).toBeLessThan(disk.rows.get("mut_old_b")!.writeOrder!);
  });

  test("the queue that reads the stored queue keeps the applies another tab recorded", async () => {
    const disk = new MemoryQueueStore();
    const leader = await freshQueue(disk);
    const follower = new MutationQueue();
    // A follower's write, forwarded to the leader.
    const shared = follower.add(update("n1", { title: "Follower" }));
    forward(leader, follower, shared);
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

  test("a replacement a follower saw before it leads is saved once its write is applied", async () => {
    const disk = new MemoryQueueStore();
    const leader = await freshQueue(disk);
    const refused = leader.add(update("n1", { title: "Old" }));
    leader.markFailed(refused, "refused");
    await leader.saved();
    // A follower reads the stored queue and queues a newer rename that the
    // leader never receives: the leader closes first.
    const follower = new MutationQueue();
    follower.mirror(await disk.loadAll());
    const newer = follower.add(update("n1", { title: "New" }));
    expect(replacedBy(follower, refused)).toBe(newer);
    follower.attachPersistence(disk);
    await follower.hydrate();
    expect(replacedBy(follower, refused)).toBe(newer);
    follower.markApplied(newer);
    follower.clear();
    await follower.saved();
    expect(replacedBy(await freshQueue(disk), refused)).toBe(newer);
  });

  test("fields one tab's applied write covered and another tab's queued write covers add up after a leader change", async () => {
    const disk = new MemoryQueueStore();
    const leader = await freshQueue(disk);
    const both = leader.add(update("n1", { title: "A", body: "a" }));
    leader.markFailed(both, "refused");
    await leader.saved();
    const follower = new MutationQueue();
    follower.mirror(await disk.loadAll());
    // The follower queues a body edit; before it is forwarded, the leader
    // applies a title edit and closes.
    const body = follower.add(update("n1", { body: "b" }));
    const title = leader.add(update("n1", { title: "B" }));
    leader.markApplied(title);
    leader.clear();
    await leader.saved();
    follower.attachPersistence(disk);
    await follower.hydrate();
    expect(replacedBy(follower, both)).toBe(body);
    follower.markApplied(body);
    follower.clear();
    await follower.saved();
    expect(replacedBy(await freshQueue(disk), both)).toBe(body);
  });

  test("adding writes of many rows takes time in proportion to their number", () => {
    const time = (count: number) => {
      const q = new MutationQueue();
      const start = performance.now();
      for (let i = 0; i < count; i++) q.add(update(`n${i}`, { title: "x" }));
      q.replacements();
      return performance.now() - start;
    };
    time(2000);
    const small = Math.max(time(4000), 1);
    const large = time(16000);
    // 4x the writes: about 4x the time; a scan per add is about 16x.
    expect(large / small).toBeLessThan(9);
  });
});

// The invariant, checked against a brute-force reference over random
// histories: writes of a few rows and owners, forwarded follower writes,
// refusals, applies, retries, dismissals, discards, owner stamps, reloads
// and leader changes.

type Kind = "insert" | "update" | "delete";
type Cover = "all" | string[];
interface RefWrite {
  id: string;
  row: string;
  kind: Kind;
  sent: string[];
  owner: string | null | undefined;
  pending: boolean;
  order: number;
  /** What applied later writes covered of this one while it was queued. */
  applied: Array<{ id: string; cover: Cover }>;
}

function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function refCovers(x: RefWrite, y: RefWrite): Cover | null {
  if (x.pending || y.pending || x.owner !== y.owner) return null;
  if (y.kind === "delete") return "all";
  if (y.kind === "insert") return x.kind === "update" ? null : "all";
  return x.kind === "update" ? y.sent : null;
}

/** The ids of the writes that together replace `x`, or null. */
function refReplacers(x: RefWrite, queued: RefWrite[]): Set<string> | null {
  const covers = [...x.applied];
  for (const y of queued) {
    if (y.row !== x.row || y.order <= x.order) continue;
    const cover = refCovers(x, y);
    if (cover !== null) covers.push({ id: y.id, cover });
  }
  const ids = new Set(covers.map((c) => c.id));
  if (covers.some((c) => c.cover === "all")) return ids;
  if (x.kind !== "update" || x.sent.length === 0) return null;
  const fields = new Set(covers.flatMap((c) => c.cover as string[]));
  return x.sent.every((f) => fields.has(f)) ? ids : null;
}

async function runHistory(seed: number, steps: number) {
  const random = rng(seed);
  const pick = <T,>(list: T[]): T | undefined => (list.length === 0 ? undefined : list[Math.floor(random() * list.length)]);
  const disk = new MemoryQueueStore();
  let leader = await freshQueue(disk);
  let follower = new MutationQueue();
  const ref = new Map<string, RefWrite>();
  let order = 0;
  // Follower writes not forwarded yet, in the order they were made.
  let unforwarded: string[] = [];
  const rows = ["r1", "r2"];
  const owners: Array<string | null> = ["a", "b", null];
  const fields = ["title", "body", "pinned"];

  const makeChange = (): { change: ClientChange; sent: string[] } => {
    const row = pick(rows)!;
    const r = random();
    if (r < 0.15) return { change: { entity: "Note", row_id: row, kind: "insert", data: { id: row, title: "t" } }, sent: [] };
    if (r < 0.25) return { change: { entity: "Note", row_id: row, kind: "delete" }, sent: [] };
    const data: Record<string, unknown> = {};
    for (const f of fields) {
      const p = random();
      if (p < 0.45) data[f] = `v${Math.floor(random() * 9)}`;
      else if (p < 0.55) data[f] = undefined;
    }
    return {
      change: { entity: "Note", row_id: row, kind: "update", data },
      sent: Object.keys(data).filter((f) => data[f] !== undefined),
    };
  };
  const queuedRef = (q: MutationQueue) => [...q.pending(), ...q.failed()].map((m) => ref.get(m.id)!);
  // An apply records what it covers of the earlier queued writes, with
  // the owners known at that moment.
  const apply = (q: MutationQueue, ids: string[]) => {
    for (const id of ids) {
      const y = ref.get(id)!;
      for (const x of queuedRef(q)) {
        if (ids.includes(x.id) || x.row !== y.row || x.order > y.order) continue;
        const cover = refCovers(x, y);
        if (cover !== null && !x.applied.some((a) => a.id === id)) x.applied.push({ id, cover });
      }
    }
    q.markAppliedMany(ids);
  };
  const check = (q: MutationQueue, label: string) => {
    const actual = q.replacements();
    const queued = queuedRef(q);
    for (const x of queued) {
      const expected = refReplacers(x, queued);
      const got = actual.get(x.id);
      if ((expected === null) !== (got === undefined) || (expected !== null && !expected.has(got!))) {
        throw new Error(`seed ${seed} ${label}: ${x.id} expected ${expected ? [...expected].join(",") : "none"}, got ${got}`);
      }
    }
    for (const id of actual.keys()) {
      if (q.get(id)?.status === "applied") throw new Error(`seed ${seed} ${label}: applied ${id} has a mark`);
    }
  };

  for (let step = 0; step < steps; step++) {
    const r = random();
    if (r < 0.25) {
      const { change, sent } = makeChange();
      const pending = random() < 0.1;
      const owner = pending ? undefined : pick(owners)!;
      const id = leader.add(change, undefined, owner, pending);
      ref.set(id, { id, row: change.row_id, kind: change.kind as Kind, sent, owner, pending, order: ++order, applied: [] });
    } else if (r < 0.37) {
      const { change, sent } = makeChange();
      const owner = pick(owners)!;
      const id = follower.add(change, undefined, owner);
      unforwarded.push(id);
      // Numbered when it reaches the queue that stores it.
      ref.set(id, { id, row: change.row_id, kind: change.kind as Kind, sent, owner, pending: false, order: 0, applied: [] });
    } else if (r < 0.45 && unforwarded.length > 0) {
      const id = unforwarded.shift()!;
      forward(leader, follower, id);
      follower.remove(id);
      ref.get(id)!.order = ++order;
    } else if (r < 0.57) {
      const m = pick(leader.pending());
      if (m) leader.markFailed(m.id, "refused");
    } else if (r < 0.69) {
      const ids = leader.pending().filter(() => random() < 0.5).map((m) => m.id);
      if (ids.length > 0) apply(leader, ids);
    } else if (r < 0.74) {
      leader.clear();
    } else if (r < 0.79) {
      const m = pick(leader.failed());
      if (m) leader.dismiss(m.id);
    } else if (r < 0.85) {
      const m = pick(leader.failed());
      if (m) {
        const x = ref.get(m.id)!;
        const id = leader.retry(m.id, undefined, undefined);
        const owner = leader.get(id)!.owner;
        ref.set(id, { ...x, id, owner, pending: false, order: ++order, applied: [] });
      }
    } else if (r < 0.88) {
      const m = pick([...leader.pending(), ...leader.failed()]);
      if (m) leader.discard(m.id);
    } else if (r < 0.91) {
      const owner = pick(owners)!;
      const stamped = leader.stampPendingOwner(owner);
      for (const id of stamped) {
        const x = ref.get(id)!;
        x.owner = owner;
        x.pending = false;
      }
      // The leader tells the other tabs (`mutations-owned`).
      follower.adoptOwners(stamped.map((id) => [id, owner]));
    } else if (r < 0.95) {
      // Reload: another queue reads what this one stored. A follower that
      // reads the stored queue computes the same marks.
      await leader.saved();
      const reloaded = await freshQueue(disk);
      const reader = new MutationQueue();
      reader.mirror(await disk.loadAll());
      check(reloaded, `reload at ${step}`);
      check(reader, `stored queue read at ${step}`);
      leader = reloaded;
    } else {
      // Leader change: the follower reads the stored queue and leads. Its
      // writes that did not reach the leader go after every stored write.
      await leader.saved();
      leader.stop();
      follower.attachPersistence(disk);
      const settled = await follower.hydrate();
      // What the engine does with the outcomes the old leader stored for
      // writes this tab held as pending (`settleStoredOutcomes`).
      const acked: string[] = [];
      for (const stored of settled) {
        if (follower.get(stored.id)?.status !== "pending") continue;
        if (stored.status === "applied") acked.push(stored.id);
        else follower.markFailed(stored.id, stored.error ?? "refused");
      }
      for (const id of unforwarded) ref.get(id)!.order = ++order;
      if (acked.length > 0) {
        apply(follower, acked);
        follower.clear();
      }
      unforwarded = [];
      leader = follower;
      follower = new MutationQueue();
      follower.mirror(await disk.loadAll());
    }
    check(leader, `step ${step}`);
  }
}

describe("replaced writes: the invariant over random histories", () => {
  test("every mark matches the reference, in the leader, after a reload and after a leader change", async () => {
    for (let seed = 1; seed <= 300; seed++) await runHistory(seed, 80);
  });
});
