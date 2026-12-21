// The tenant rules of the write queue, checked as rules over many orders of
// events, and one test per case. Parity with the Swift
// `TenantInvariantTests`.
//
// - I1: a write made while the app was shown tenant A is never applied by
//   the server under tenant B.
// - I2: every write made under the final tenant reaches the server once.
// - I3: a write made under another tenant stays queued, is not reported as
//   failed, and reaches the server once, under its own tenant, after a
//   switch back to it.
// - I4: no automatic push runs after `stop()`.
//
// The fake server checks each push's `expect` against its own session, as
// the real one does (409 SESSION_CHANGED). Its session moves to a
// requested tenant when the engine reads `/api/auth/me` after
// `notifySessionChanged`, or at once when a test moves it without telling
// the engine (a switch from another tab or device).

import "fake-indexeddb/auto";
import { afterEach, describe, expect, test } from "bun:test";

import { IndexedDBPersistence, MutationRejectedError, SyncEngine } from "./index";

/** A point a test stops the engine at. */
class Gate {
  private armed = false;
  reached = false;
  private waiters: (() => void)[] = [];
  arm(): void {
    this.armed = true;
    this.reached = false;
  }
  release(): void {
    this.armed = false;
    const all = this.waiters;
    this.waiters = [];
    for (const w of all) w();
  }
  async wait(): Promise<void> {
    if (!this.armed) return;
    this.reached = true;
    await new Promise<void>((resolve) => this.waiters.push(resolve));
  }
}

/** Replica storage whose `clear()` can stop at a gate. */
class GatedPersistence extends IndexedDBPersistence {
  readonly clearGate = new Gate();
  override async clear(): Promise<boolean> {
    await this.clearGate.wait();
    return super.clear();
  }
}

/** The server's tenant, the switch the next session read applies, and the
 *  tenant each pushed write was applied under, by title. */
class World {
  tenant = "org-a";
  requested: string | null = null;
  applied: { title: string; tenant: string }[] = [];
  pushes = 0;
  /** Pushes the session check refused. */
  refused = 0;
  /** Refuse every push whose `expect` names a tenant, whatever the
   *  session (a server and a session read that disagree). */
  refuseAll = false;
  failNextPush = false;
  readonly meAnswer = new Gate();
  private seq = 0;

  fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/auth/me")) {
      if (this.requested !== null) {
        this.tenant = this.requested;
        this.requested = null;
      }
      const body = { user_id: "u1", tenant_id: this.tenant, is_admin: false, roles: [] };
      await this.meAnswer.wait();
      return new Response(JSON.stringify(body), { status: 200 });
    }
    if (url.includes("/api/sync/push")) {
      if (this.failNextPush) {
        this.failNextPush = false;
        throw new TypeError("offline");
      }
      this.pushes += 1;
      const req = JSON.parse(String(init?.body ?? "{}")) as {
        changes: { op_id?: string; data?: { title?: string } }[];
        expect?: { user_id: string | null; tenant_id: string | null };
      };
      if (
        req.expect &&
        (this.refuseAll || req.expect.user_id !== "u1" || req.expect.tenant_id !== this.tenant)
      ) {
        this.refused += 1;
        return new Response(
          JSON.stringify({ error: { code: "SESSION_CHANGED", message: "The session changed." } }),
          { status: 409 },
        );
      }
      const results = req.changes.map((c) => {
        if (typeof c.data?.title === "string") {
          this.applied.push({ title: c.data.title, tenant: this.tenant });
        }
        this.seq += 1;
        return { op_id: c.op_id, status: "applied", seq: this.seq };
      });
      return new Response(
        JSON.stringify({
          applied: results.length,
          errors: [],
          results,
          cursor: { last_seq: this.seq },
          max_applied_seq: this.seq,
        }),
        { status: 200 },
      );
    }
    if (url.includes("/api/sync/pull")) {
      return new Response(
        JSON.stringify({ changes: [], cursor: { last_seq: this.seq }, has_more: false }),
        { status: 200 },
      );
    }
    return new Response("{}", { status: 200 });
  }) as typeof fetch;
}

const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

async function until(cond: () => boolean, ms = 1000): Promise<boolean> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (cond()) return true;
    await tick(2);
  }
  return cond();
}

/** Engines and storage the tests opened; stopped and closed after each. */
const opened: { engine: SyncEngine; persistence: GatedPersistence }[] = [];

async function makeEngine(
  world: World,
  opts: { name?: string; conflictDetection?: boolean } = {},
): Promise<{ engine: SyncEngine; persistence: GatedPersistence }> {
  globalThis.fetch = world.fetch;
  const persistence = new GatedPersistence(opts.name ?? `tenant-${Math.random().toString(36).slice(2)}`);
  const engine = new SyncEngine({
    baseUrl: "http://test.invalid",
    persistence,
    multiTab: false,
    transport: "poll",
    pollInterval: 1e9,
    reconcileOnVisibility: false,
    conflictDetection: opts.conflictDetection,
  });
  opened.push({ engine, persistence });
  await engine.start();
  await engine.notifySessionChanged();
  return { engine, persistence };
}

/** Titles of the Note rows on screen. */
function shownTitles(engine: SyncEngine): string[] {
  return engine.store.list("Note").map((r) => String((r as { title?: unknown }).title));
}

function shownTenant(engine: SyncEngine): string | null {
  return engine.resolvedSession().tenantId ?? null;
}

type Made = {
  title: string;
  madeUnder: string | null;
  releasedBeforeSwitch: boolean;
  result?: "ok" | "discarded" | { other: unknown };
};

function track(made: Made, p: Promise<unknown>): Promise<void> {
  return p.then(
    () => {
      made.result = "ok";
    },
    (e: unknown) => {
      made.result = e instanceof MutationRejectedError && e.code === "DISCARDED" ? "discarded" : { other: e };
    },
  );
}

type Switch = "sameTenant" | "newTenant" | "twoQuickChanges";
type Stage = "sessionRead" | "replicaClear";
type Action = "write" | "push" | "writeAndPush" | "stop";

async function run(sw: Switch, stage: Stage, action: Action): Promise<string[]> {
  const label = `${sw}/${stage}/${action}`;
  const world = new World();
  const { engine, persistence } = await makeEngine(world);
  const made: Made[] = [];
  const settles: Promise<void>[] = [];

  // A write for org A that waits in the queue (its first push fails).
  world.failNextPush = true;
  const w0: Made = { title: "w0", madeUnder: shownTenant(engine), releasedBeforeSwitch: true };
  made.push(w0);
  await track(w0, engine.insert("Note", { title: "w0" }));

  const gate = stage === "sessionRead" ? world.meAnswer : persistence.clearGate;
  gate.arm();
  world.requested = sw === "sameTenant" ? "org-a" : "org-b";
  const first = engine.notifySessionChanged();
  const reached = await until(() => gate.reached);

  let second: Promise<void> | null = null;
  let stoppedAt: number | null = null;
  if (reached) {
    if (sw === "twoQuickChanges") {
      world.requested = "org-c";
      second = engine.notifySessionChanged();
      await until(() => world.tenant === "org-c");
    }
    if (action === "write" || action === "writeAndPush") {
      const w1: Made = { title: "w1", madeUnder: shownTenant(engine), releasedBeforeSwitch: false };
      made.push(w1);
      settles.push(track(w1, engine.insert("Note", { title: "w1" })));
    }
    if (action === "push" || action === "writeAndPush") {
      void engine.push();
      await tick(10);
    }
    if (action === "stop") {
      engine.stop();
      stoppedAt = world.pushes + world.refused;
    }
  }
  gate.release();
  await first;
  await second;
  await tick(100);

  const pushesAfterStop = stoppedAt !== null && world.pushes + world.refused !== stoppedAt;
  if (stoppedAt !== null) {
    // `start()` opens the storage again.
    persistence.connection?.close();
    await engine.start();
  }
  const w2: Made = { title: "w2", madeUnder: shownTenant(engine), releasedBeforeSwitch: false };
  made.push(w2);
  settles.push(track(w2, engine.insert("Note", { title: "w2" })));
  await engine.push();
  await Promise.race([Promise.all(settles), tick(1000)]);
  const finalTenant = world.tenant;

  const broken: string[] = [];
  if (stoppedAt !== null && pushesAfterStop) {
    broken.push(`${label}: I4 a push ran after stop()`);
  }
  // I1 and I2, before any switch back.
  for (const m of made) {
    const hits = world.applied.filter((a) => a.title === m.title);
    if (m.madeUnder !== null) {
      for (const h of hits) {
        if (h.tenant !== m.madeUnder) {
          broken.push(`${label}: I1 ${m.title} made under ${m.madeUnder} applied under ${h.tenant}`);
        }
      }
    }
    if (m.madeUnder === finalTenant && hits.length !== 1) {
      broken.push(`${label}: I2 ${m.title} made under ${finalTenant} applied ${hits.length} times`);
    }
  }
  // I3: switch back to each other tenant a write was made under; its
  // writes go then, once, under that tenant.
  const others = [...new Set(made.map((m) => m.madeUnder))].filter(
    (t): t is string => t !== null && t !== finalTenant,
  );
  for (const tenant of others) {
    world.requested = tenant;
    await engine.notifySessionChanged();
    await engine.push();
    await until(() =>
      made.filter((m) => m.madeUnder === tenant).every((m) => world.applied.some((a) => a.title === m.title)),
    );
  }
  await Promise.race([Promise.all(settles), tick(500)]);
  engine.stop();
  await tick(20);
  persistence.connection?.close();
  opened.splice(opened.findIndex((o) => o.engine === engine), 1);

  for (const m of made) {
    const hits = world.applied.filter((a) => a.title === m.title);
    if (m.madeUnder !== null) {
      for (const h of hits) {
        if (h.tenant !== m.madeUnder) {
          broken.push(`${label}: I1 ${m.title} made under ${m.madeUnder} applied under ${h.tenant}`);
        }
      }
      if (hits.length !== 1) {
        broken.push(`${label}: I3 ${m.title} made under ${m.madeUnder} applied ${hits.length} times`);
      }
    }
    if (m.result === "discarded") {
      broken.push(`${label}: I3 ${m.title} was discarded`);
    } else if (m.result !== undefined && typeof m.result === "object") {
      broken.push(`${label}: I3 ${m.title} failed with ${String(m.result.other)}`);
    } else if (!m.releasedBeforeSwitch && m.result === undefined) {
      broken.push(`${label}: I3 ${m.title} never settled`);
    }
  }
  return broken;
}

describe("tenant rules of the write queue", () => {
  const realFetch = globalThis.fetch;
  afterEach(async () => {
    for (const { engine, persistence } of opened.splice(0)) {
      engine.stop();
      persistence.clearGate.release();
      await tick(20);
      persistence.connection?.close();
    }
    globalThis.fetch = realFetch;
  });

  test("no order of events breaks the tenant rules", async () => {
    const broken: string[] = [];
    for (const sw of ["sameTenant", "newTenant", "twoQuickChanges"] as Switch[]) {
      for (const stage of ["sessionRead", "replicaClear"] as Stage[]) {
        for (const action of ["write", "push", "writeAndPush", "stop"] as Action[]) {
          broken.push(...(await run(sw, stage, action)));
        }
      }
    }
    expect(broken).toEqual([]);
  }, 60_000);

  test("a push while the session read of a reported change is in flight applies no write of the previous tenant", async () => {
    const world = new World();
    const { engine } = await makeEngine(world);
    world.failNextPush = true;
    await engine.insert("Note", { title: "for org a" });
    world.meAnswer.arm();
    world.requested = "org-b";
    const change = engine.notifySessionChanged();
    await until(() => world.meAnswer.reached);
    // The server is on org B already; the engine has not read it.
    await engine.push();
    world.meAnswer.release();
    await change;
    await tick(50);
    expect(world.applied.filter((a) => a.title === "for org a")).toEqual([]);
    // Held, not dropped: it goes after a switch back to org A.
    expect(engine.pendingCount()).toBe(1);
    world.requested = "org-a";
    await engine.notifySessionChanged();
    await engine.push();
    await until(() => world.applied.length > 0);
    engine.stop();
    expect(world.applied).toEqual([{ title: "for org a", tenant: "org-a" }]);
  });

  test("a write made before an org switch nobody reported is refused by the server and held", async () => {
    const world = new World();
    const { engine } = await makeEngine(world);
    world.failNextPush = true;
    const made: Made = { title: "made in a", madeUnder: "org-a", releasedBeforeSwitch: false };
    await track(made, engine.insert("Note", { title: "made in a" }));
    // Another tab or device switches the session to org B. No
    // `session-changed` frame reaches this engine.
    world.tenant = "org-b";
    await engine.push();
    await until(() => shownTenant(engine) === "org-b");
    await tick(50);
    expect(world.refused).toBeGreaterThanOrEqual(1);
    expect(world.applied).toEqual([]);
    // The 409 made the engine read the session: it shows org B now and
    // holds the org-A write, which the outbox does not show in org B.
    expect(shownTenant(engine)).toBe("org-b");
    expect(engine.pendingCount()).toBe(1);
    expect(engine.outbox().pending).toEqual([]);
    expect(made.result).toBe("ok");

    // A write made in org B goes.
    await engine.insert("Note", { title: "made in b" });
    await until(() => world.applied.length === 1);
    expect(world.applied).toEqual([{ title: "made in b", tenant: "org-b" }]);

    world.requested = "org-a";
    await engine.notifySessionChanged();
    await engine.push();
    await until(() => world.applied.length === 2);
    engine.stop();
    expect(world.applied).toEqual([
      { title: "made in b", tenant: "org-b" },
      { title: "made in a", tenant: "org-a" },
    ]);
  });

  test("a server that keeps refusing pushes is asked again with backoff, not in a loop", async () => {
    const world = new World();
    const { engine } = await makeEngine(world);
    world.refuseAll = true;
    void engine.insert("Note", { title: "x" }).catch(() => {});
    await tick(600);
    engine.stop();
    // The first refusal reads the session and pushes again at once; the
    // next one waits a second before the push after it.
    expect(world.refused).toBeGreaterThanOrEqual(2);
    expect(world.refused).toBeLessThanOrEqual(3);
    expect(world.applied).toEqual([]);
  });

  test("a write made during the tenant reset, before the new session commits, is held and sent after a switch back", async () => {
    const world = new World();
    const { engine, persistence } = await makeEngine(world);
    persistence.clearGate.arm();
    world.requested = "org-b";
    const change = engine.notifySessionChanged();
    await until(() => persistence.clearGate.reached);
    expect(shownTenant(engine)).toBe("org-a");
    const made: Made = { title: "made under a", madeUnder: "org-a", releasedBeforeSwitch: false };
    const settled = track(made, engine.insert("Note", { title: "made under a" }));
    persistence.clearGate.release();
    await change;
    await Promise.race([settled, tick(500)]);
    await engine.push();
    expect(world.applied.filter((a) => a.title === "made under a")).toEqual([]);
    expect(made.result).toBe("ok");
    expect(engine.pendingCount()).toBe(1);
    // Org B does not show it.
    expect(shownTitles(engine)).toEqual([]);

    world.requested = "org-a";
    await engine.notifySessionChanged();
    await engine.push();
    await until(() => world.applied.length > 0);
    engine.stop();
    expect(world.applied).toEqual([{ title: "made under a", tenant: "org-a" }]);
  });

  test("a write held for org A is not shown after a reload in org B, and shows again back in org A", async () => {
    const world = new World();
    const name = `tenant-reload-${Math.random().toString(36).slice(2)}`;
    const first = await makeEngine(world, { name });
    world.failNextPush = true;
    await first.engine.insert("Note", { title: "draft in a" });
    world.requested = "org-b";
    await first.engine.notifySessionChanged();
    expect(shownTitles(first.engine)).toEqual([]);
    first.engine.stop();
    await tick(20);
    first.persistence.connection?.close();

    // The reload: the stored queue holds the org A write, the server is on
    // org B.
    const { engine } = await makeEngine(world, { name });
    await tick(20);
    expect(engine.pendingCount()).toBe(1);
    expect(shownTitles(engine)).toEqual([]);
    expect(world.applied).toEqual([]);

    world.requested = "org-a";
    await engine.notifySessionChanged();
    expect(shownTitles(engine)).toEqual(["draft in a"]);
    await engine.push();
    await until(() => world.applied.length > 0);
    engine.stop();
    expect(world.applied).toEqual([{ title: "draft in a", tenant: "org-a" }]);
  });

  test("an edit applied in org B does not move the conflict base of an edit held for org A", async () => {
    const world = new World();
    const { engine } = await makeEngine(world, { conflictDetection: true });
    const id = await engine.insert("Note", { title: "shared" });
    world.failNextPush = true;
    await engine.update("Note", id, { title: "edit in a" });
    const held = engine.mutations.pending()[0]!;
    const base = held.change.base_seq;
    expect(base).toBeDefined();

    world.requested = "org-b";
    await engine.notifySessionChanged();
    await engine.update("Note", id, { title: "edit in b" });
    await until(() => world.applied.some((a) => a.title === "edit in b"));
    await tick(20);
    expect(engine.mutations.get(held.id)?.change.base_seq).toBe(base);
    engine.stop();
  });

  test("a write made for the new tenant during the reset is kept and sent once", async () => {
    const world = new World();
    const { engine, persistence } = await makeEngine(world);
    persistence.clearGate.arm();
    world.requested = "org-b";
    const change = engine.notifySessionChanged();
    await until(() => persistence.clearGate.reached);
    persistence.clearGate.release();
    // Commit runs right after the clear; the re-pull follows.
    await until(() => shownTenant(engine) === "org-b");
    const made: Made = { title: "for org b", madeUnder: "org-b", releasedBeforeSwitch: false };
    const settled = track(made, engine.insert("Note", { title: "for org b" }));
    await change;
    await Promise.race([settled, tick(1000)]);
    engine.stop();
    expect(world.applied.filter((a) => a.title === "for org b")).toEqual([{ title: "for org b", tenant: "org-b" }]);
    expect(made.result).toBe("ok");
  });

  test("a follower forwards each write with the tenant of the session it was made in", async () => {
    const engine = new SyncEngine({ baseUrl: "http://test.invalid", persist: false, multiTab: false });
    const internals = engine as unknown as {
      isMultiTabLeader: boolean;
      sessionChain: Promise<void>;
      broadcastToTabs: (msg: Record<string, unknown>) => void;
      multiTabHooks: () => { onSessionReceived: (s: unknown) => void };
    };
    const sent: Record<string, unknown>[] = [];
    internals.broadcastToTabs = (msg) => sent.push(msg);
    internals.isMultiTabLeader = false;
    const hooks = internals.multiTabHooks();
    hooks.onSessionReceived({ userId: "u1", tenantId: "org-b", isAdmin: false, roles: [], avatarUrl: null });
    await internals.sessionChain;
    void engine.insert("Note", { title: "x" }).catch(() => {});
    await tick(10);
    const forward = sent.find((m) => m.type === "mutations") as
      | { ops: { id: string; owner?: string | null; tenant?: string | null }[] }
      | undefined;
    expect(forward).toBeDefined();
    expect(forward!.ops[0]).toMatchObject({ owner: "u1", tenant: "org-b" });
    engine.stop();
  });

  test("a leader holds a follower's write made in another tenant and sends the one made in its own", async () => {
    const world = new World();
    const { engine } = await makeEngine(world);
    const internals = engine as unknown as {
      broadcastToTabs: (msg: Record<string, unknown>) => void;
      multiTabHooks: () => { onMutationsForwarded: (ops: unknown[]) => void };
    };
    internals.broadcastToTabs = () => {};
    const op = (id: string, tenant: string) => ({
      id,
      change: { entity: "Note", row_id: id, kind: "insert", data: { id, title: id }, op_id: id },
      status: "pending",
      owner: "u1",
      tenant,
      createdAt: Date.now(),
      queuedAt: Date.now(),
    });
    internals.multiTabHooks().onMutationsForwarded([op("made-in-b", "org-b"), op("made-in-a", "org-a")]);
    await until(() => world.applied.length > 0);
    await tick(20);
    expect(world.applied).toEqual([{ title: "made-in-a", tenant: "org-a" }]);
    expect(engine.mutations.get("made-in-b")?.status).toBe("pending");
    expect(world.refused).toBe(0);
    engine.stop();
  });
});
