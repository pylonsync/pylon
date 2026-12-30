// Scenario tests for the sync engine. Each test reads like a story
// of timed events — set up the server, boot the engine, drive
// state changes through the harness, and assert at each step.
//
// Every test here pins a real fix the engine has shipped. When one
// fails, look at the commit named in the comment for context.
//
// Hardening principle: every assertion has to FAIL if the named fix
// is reverted. Tests that pass under both the fixed and broken engine
// are decorative and not allowed here.

import { afterEach, describe, expect, test } from "bun:test";

import type { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

const tenantScopedVisibility = (
  _e: string,
  rows: Array<Record<string, unknown>>,
  auth: { tenantId: string | null },
) => rows.filter((r) => r.orgId === auth.tenantId);

describe("sync scenarios", () => {
  let env: TestEnv | null = null;

  afterEach(async () => {
    if (env) {
      await env.dispose();
      env = null;
    }
  });

  // Pins: 2a79897e (drop first-load reconcile that races against
  // selectOrg). Before this fix, the engine's start() ran reconcile
  // immediately after the first pull. If the page's bootstrap effect
  // called selectOrg AFTER mount, reconcile would already have
  // fetched every entity under tenant=null, gotten zero rows, and
  // tombstoned the IndexedDB-hydrated cache before selectOrg
  // landed. Symptom: rows render briefly then "flash away."
  //
  // Runs under `transport: "poll"` so the WS-onopen reconcile
  // (which is a separate path with its own race semantics) doesn't
  // muddle the isolation. The fix being pinned is specifically the
  // reconcile call that USED to live in start() and now doesn't.
  // If that reconcile is reintroduced, this test fails — it counts
  // /api/entities/Recording/cursor fetches and expects ZERO during
  // start(), since the cached cursor list ("Recording") would be
  // swept under tenant=null.
  test("first-load reconcile does not race selectOrg", async () => {
    env = createTestEnv({
      visible: tenantScopedVisibility,
      transport: "poll",
    });
    env.server.seed("Recording", [
      { id: "r1", orgId: "org-a", title: "alive" },
    ]);
    env.signIn({ userId: "u1", tenantId: null });

    env.engine.store.applyChange({
      seq: 0,
      entity: "Recording",
      row_id: "r1",
      kind: "insert",
      data: { id: "r1", orgId: "org-a", title: "alive" },
      timestamp: "",
    });

    const beforeStart = env.transport.fetchCount();
    await env.start();
    // Snapshot fetch count immediately after start to assert the
    // in-start path didn't fetch the entity cursor endpoint.
    const afterStart = env.transport.fetchCount();
    expect(env.engine.store.list("Recording")).toHaveLength(1);

    // The in-start sequence should be /api/auth/me + /api/sync/pull
    // ONLY. Reverting 2a79897e adds /api/entities/Recording/cursor.
    expect(afterStart - beforeStart).toBeLessThanOrEqual(2);

    env.selectOrg("org-a");
    await env.engine.notifySessionChanged();
    await env.flush();

    expect(env.engine.store.list("Recording")).toHaveLength(1);
  });

  // Pins: 5b104b34 (null→tenant first-resolution doesn't reset replica).
  // refreshResolvedSession was calling resetReplica on every tenant
  // change. When the engine started under tenant=null and selectOrg
  // later set tenant=X, the "change" wiped local rows even though
  // they were the right rows all along.
  //
  // Poll transport keeps the WS-onopen reconcile from muddling the
  // assertion — the fix being pinned lives in refreshResolvedSession,
  // not in any WS path. `notifySessionChanged()` drives the engine
  // refresh deterministically.
  test("null → tenant flip does not reset cached rows", async () => {
    env = createTestEnv({
      visible: tenantScopedVisibility,
      transport: "poll",
    });
    env.server.seed("Recording", [{ id: "r1", orgId: "org-a" }]);
    env.signIn({ userId: "u1", tenantId: null });

    env.engine.store.applyChange({
      seq: 0,
      entity: "Recording",
      row_id: "r1",
      kind: "insert",
      data: { id: "r1", orgId: "org-a" },
      timestamp: "",
    });

    await env.start();
    expect(env.engine.store.list("Recording")).toHaveLength(1);

    env.selectOrg("org-a"); // null → X
    await env.engine.notifySessionChanged();
    await env.flush();

    expect(env.engine.store.list("Recording")).toHaveLength(1);
  });

  // Pins: dc43edc6 (reconcile bails on mid-fetch session flip).
  // The cursor guard already covered "WS event landed mid-fetch";
  // this fix added the parallel guard for session changes — if the
  // resolved session changes between fetch dispatch and fetch
  // return, the apply pass is skipped (otherwise rows filtered
  // under the OLD session would tombstone rows that ARE visible
  // under the NEW session).
  //
  // We trigger the race via the `beforeListEntityRows` hook: when
  // the engine fetches /api/entities/Recording/cursor under tenant=
  // org-a, the hook flips the session to org-b right before the
  // server serializes the response. The engine's session-signature
  // check after the await catches the flip and skips the apply.
  test("reconcile bails when session flips mid-fetch", async () => {
    let firstFetch = true;
    env = createTestEnv({
      // Visibility is gated by an `editor` role. Test starts with
      // role=editor (row visible), then the hook strips the role
      // mid-fetch — server now returns []. If the engine's
      // session-guard works, it sees the signature flip and skips
      // the apply; r1 stays in the store. Without the guard, the
      // empty server response would tombstone r1.
      visible: (_e, rows, auth) =>
        auth.roles.includes("editor") ? rows : [],
      transport: "poll",
      beforeListEntityRows: async (entity) => {
        if (entity === "Recording" && firstFetch) {
          firstFetch = false;
          if (env?.token) env.server.mutateSession(env.token, { roles: [] });
          await env!.engine.notifySessionChanged();
        }
      },
    });
    env.server.seed("Recording", [
      { id: "r1", orgId: "org-a", title: "alive" },
    ]);
    env.signIn({ userId: "u1", tenantId: "org-a", roles: ["editor"] });
    await env.start();
    await env.flush();
    expect(env.engine.store.list("Recording")).toHaveLength(1);

    await env.engine.reconcile(["Recording"]);
    await env.flush();

    // Role change doesn't trigger resetReplica (only tenant flips
    // do). So the only way r1 survives is via the session-guard
    // skipping the apply of the empty server snapshot.
    expect(env.engine.store.get("Recording", "r1")).not.toBeNull();
  });

  // Pins: 38225996 (useQuery skips loading flash on cached refresh).
  // isHydrated() flips true after IndexedDB hydration settles —
  // even when the disk replica was empty. Without that, a freshly-
  // empty entity stuck loading=true forever.
  test("isHydrated() flips true after start() even with empty replica", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    expect(env.engine.isHydrated()).toBe(false);
    await env.start();
    expect(env.engine.isHydrated()).toBe(true);
  });

  // Live server pushes propagate via WS without polling.
  test("server-side insert reaches the engine via WS", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();
    expect(env.engine.store.list("Note")).toHaveLength(0);

    env.server.insert("Note", { id: "n1", title: "hello" });
    await env.flush(50);

    expect(env.engine.store.list("Note")).toHaveLength(1);
    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "hello" });
  });

  // Live server-side delete propagates and removes the local row.
  test("server-side delete tombstones the local row", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();
    env.server.insert("Note", { id: "n1", title: "hello" });
    await env.flush(50);
    expect(env.engine.store.list("Note")).toHaveLength(1);

    env.server.delete("Note", "n1");
    await env.flush(50);
    expect(env.engine.store.list("Note")).toHaveLength(0);
  });

  // Server-side update lands and overwrites the local row (not just
  // append + duplicate). Pins the "ws update kind" path of
  // enqueueApply that's distinct from insert.
  test("server-side update propagates and overwrites local row", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();
    env.server.insert("Note", { id: "n1", title: "hello" });
    await env.flush(50);
    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "hello" });

    env.server.update("Note", "n1", { title: "updated" });
    await env.flush(50);
    expect(env.engine.store.list("Note")).toHaveLength(1);
    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "updated" });
  });

  // Multi-tenant policy isolation: rows scoped to org-a are invisible
  // to a session pinned to org-b on pull. Server-filtered, not just
  // client-filtered. Seeded rows now ARE in the log, so pull at
  // since=0 returns the org-b row without an explicit reconcile —
  // exactly the way production clients discover initial state.
  test("multi-tenant: org-b session cannot see org-a's rows on pull", async () => {
    env = createTestEnv({ visible: tenantScopedVisibility });
    env.server.seed("Recording", [
      { id: "a1", orgId: "org-a" },
      { id: "b1", orgId: "org-b" },
    ]);

    env.signIn({ userId: "u-b", tenantId: "org-b" });
    await env.start();

    const rows = env.engine.store.list("Recording");
    expect(rows).toHaveLength(1);
    expect((rows[0] as { id?: string }).id).toBe("b1");
  });

  // Real org switch X → Y must reset the replica AND re-pull under
  // the new tenant. Pins the second half of 5b104b34 — the
  // X-to-X-prime path that does call resetReplica + pull(). No
  // manual `engine.reconcile(...)` after the switch: if the engine
  // doesn't drive the re-pull itself, this test fails.
  test("real org switch (X → Y) resets replica and re-pulls", async () => {
    env = createTestEnv({ visible: tenantScopedVisibility });
    env.server.seed("Recording", [
      { id: "a1", orgId: "org-a", title: "alice" },
      { id: "b1", orgId: "org-b", title: "bob" },
    ]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    await env.flush();
    expect(env.engine.store.get("Recording", "a1")).not.toBeNull();
    expect(env.engine.store.get("Recording", "b1")).toBeNull();

    env.selectOrg("org-b");
    // Refresh runs async via the WS session-changed envelope; give
    // it room to call /api/auth/me, resetReplica, and re-pull.
    await env.flush(100);

    expect(env.engine.store.get("Recording", "a1")).toBeNull();
    expect(env.engine.store.get("Recording", "b1")).not.toBeNull();
  });

  // MEMBER-SCOPED ORG SWITCH (pins resetOnTenantFlip: false). When every
  // read policy is membership-scoped, the replica is valid across ALL the
  // user's orgs at once — the tenant-flip wipe + from-zero re-bootstrap is
  // pure waste (the "switch orgs → blank dashboard for seconds" cost). With
  // the flag, a switch keeps every row and does NOT re-snapshot; the UI
  // just filters by the live tenantId.
  test("resetOnTenantFlip:false keeps the replica and skips the re-snapshot on org switch", async () => {
    // Default visibility (no tenant filter) models membership-scoped reads:
    // the caller sees every org's rows regardless of the active tenant.
    env = createTestEnv({ transport: "poll", resetOnTenantFlip: false });
    env.server.seed("Recording", [
      { id: "a1", orgId: "org-a", title: "alice" },
      { id: "b1", orgId: "org-b", title: "bob" },
    ]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    await env.flush();
    expect(env.engine.store.get("Recording", "a1")).not.toBeNull();
    expect(env.engine.store.get("Recording", "b1")).not.toBeNull();

    const snapshotsBefore = env.server.snapshotPullCount;
    env.selectOrg("org-b");
    await env.engine.notifySessionChanged();
    await env.flush(100);

    // No wipe: every org's rows survived the switch.
    expect(env.engine.store.get("Recording", "a1")).not.toBeNull();
    expect(env.engine.store.get("Recording", "b1")).not.toBeNull();
    // No re-bootstrap: zero additional since=0 snapshot pulls. (The
    // default-path test above proves the flag's absence still wipes.)
    expect(env.server.snapshotPullCount - snapshotsBefore).toBe(0);
  });

  // Reactive query subscription delivers a result over WS AND emits
  // the outbound `reactive-subscribe` envelope. Both directions of
  // the wire contract are pinned: the engine must SEND the
  // subscribe message (without it the server's ReactiveRegistry
  // never sees the spec, and the engine receives no results), and
  // it must ROUTE the resulting `reactive-result` envelope back to
  // the local handler.
  test("reactive-subscribe is sent over WS and reactive-result is routed", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();

    let delivered: unknown = null;
    env.engine.subscribeReactive("sub-1", "myQuery", { foo: 1 }, (msg) => {
      if (msg.kind === "result") delivered = msg.result;
    });
    // The engine sends `reactive-subscribe` over the WS. Give the
    // mock WS open promise a chance to flush.
    await env.flush();
    const sent = env.server.receivedWsMessages.find(
      (entry) =>
        entry.userId === "u1" &&
        typeof entry.msg === "object" &&
        entry.msg !== null &&
        (entry.msg as { type?: string }).type === "reactive-subscribe" &&
        (entry.msg as { sub_id?: string }).sub_id === "sub-1",
    );
    expect(sent).toBeDefined();

    env.server.pushToUser("u1", {
      type: "reactive-result",
      sub_id: "sub-1",
      result: { rows: [{ id: "x" }] },
    });
    await env.flush();

    expect(delivered).toMatchObject({ rows: [{ id: "x" }] });
  });

  // Tombstone seq-guard: once a row is deleted at seq=N, a stale
  // insert/update with seq < N must NOT resurrect it. Pins the
  // tombstone bookkeeping in LocalStore.applyChange().
  test("tombstoned row is not resurrected by stale lower-seq event", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();

    env.engine.store.applyChange({
      seq: 100,
      entity: "Note",
      row_id: "n1",
      kind: "delete",
      data: { id: "n1" },
      timestamp: "",
    });
    expect(env.engine.store.get("Note", "n1")).toBeNull();

    env.engine.store.applyChange({
      seq: 50,
      entity: "Note",
      row_id: "n1",
      kind: "insert",
      data: { id: "n1", title: "STALE" },
      timestamp: "",
    });
    expect(env.engine.store.get("Note", "n1")).toBeNull();

    env.engine.store.applyChange({
      seq: 200,
      entity: "Note",
      row_id: "n1",
      kind: "insert",
      data: { id: "n1", title: "fresh" },
      timestamp: "",
    });
    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "fresh" });
  });

  // Stale WS retransmit at the engine level: an event with seq <=
  // cursor.last_seq must be dropped by enqueueApply before the
  // store ever sees it. Pins the per-event monotonic filter at
  // index.ts:580. Sending the WS event with seq=1 after the cursor
  // has advanced past it should be a no-op.
  test("WS retransmit with stale seq is dropped by enqueueApply", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();

    env.server.insert("Note", { id: "n1", title: "fresh" });
    env.server.insert("Note", { id: "n2", title: "two" });
    await env.flush(50);
    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "fresh" });

    // Push a manual envelope claiming to be seq=1 with stale data
    // for n1 — engine's monotonic filter sees seq=1 <= cursor and
    // drops it before the store applies it.
    env.server.pushToUser("u1", {
      seq: 1,
      entity: "Note",
      row_id: "n1",
      kind: "update",
      data: { id: "n1", title: "STALE" },
      timestamp: "",
    });
    await env.flush();

    expect(env.engine.store.get("Note", "n1")).toMatchObject({ title: "fresh" });
  });

  // serverOnly field stripping (pins commits cf71992f / 109bed48):
  // fields the schema declares server-only must never reach the
  // client replica. The harness's `projectRow` strips `secret`
  // before serialization, mimicking how production projects rows
  // on the wire path. Engine should never observe the stripped
  // field, neither via pull nor via WS.
  test("serverOnly field is stripped before reaching the engine", async () => {
    env = createTestEnv({
      projectRow: (_entity, row) => {
        const r = row as Record<string, unknown>;
        const { secret: _omit, ...rest } = r;
        return rest as typeof row;
      },
    });
    env.server.seed("Note", [
      { id: "n1", title: "hi", secret: "shh" },
    ]);
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush();

    const row = env.engine.store.get("Note", "n1") as Record<string, unknown> | null;
    expect(row).not.toBeNull();
    expect(row).toMatchObject({ title: "hi" });
    expect(row).not.toHaveProperty("secret");

    // Also verify WS-delivered updates are stripped.
    env.server.update("Note", "n1", { title: "edited", secret: "leak" });
    await env.flush(50);
    const after = env.engine.store.get("Note", "n1") as Record<string, unknown> | null;
    expect(after).toMatchObject({ title: "edited" });
    expect(after).not.toHaveProperty("secret");
  });

  // 410 RESYNC_REQUIRED handler (pins the cursor-mismatch recovery
  // path): on 410, engine resets the replica and re-pulls from
  // seq=0. Without the handler the cursor stays ahead of the
  // server forever and pulls return empty.
  test("410 RESYNC_REQUIRED triggers resetReplica + re-pull", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "before" }]);
    await env.start();
    await env.flush();
    expect(env.engine.store.list("Note")).toHaveLength(1);

    // Push a stale local row that should be cleared by resetReplica.
    env.engine.store.applyChange({
      seq: 99999,
      entity: "Note",
      row_id: "stale-only",
      kind: "insert",
      data: { id: "stale-only", title: "ghost" },
      timestamp: "",
    });
    expect(env.engine.store.get("Note", "stale-only")).not.toBeNull();

    // Add a fresh canonical row so the post-410 re-pull has new
    // state to deliver, then prime the 410 and trigger a pull.
    env.server.insert("Note", { id: "n2", title: "after-410" });
    env.server.primeNextPullStatus(410);
    await env.engine.pull();
    await env.flush();

    // After 410, ghost is cleared (resetReplica wiped local-only
    // rows) and canonical rows are present (re-pull from seq=0).
    expect(env.engine.store.get("Note", "stale-only")).toBeNull();
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();
    expect(env.engine.store.get("Note", "n2")).not.toBeNull();
  });

  // EGRESS STORM GUARD (pins the circuit-breaker fix). When every delta
  // pull 410s but snapshots succeed — a client bouncing between cluster
  // instances whose in-memory change logs diverge — the client must
  // snapshot ONCE then back off, NOT re-snapshot on every pull.
  //
  // The bug: the breaker reset `consecutive_410s = 0` on every
  // successful pull, including the cursor=0 snapshot a 410 triggers. So
  // a 410 → full snapshot → 410 ping-pong reset the breaker each cycle
  // and the backoff never engaged. The result was a full `select *`
  // snapshot of EVERY entity ~every 3 seconds, indefinitely — a ~280GB
  // PlanetScale egress bill. The fix clears the breaker only on a
  // successful DELTA pull (cursor stable), never on the snapshot itself.
  test("repeated delta 410s back off instead of re-snapshotting (egress storm)", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "x" }]);
    await env.start();
    await env.flush();

    // Baseline: start() did exactly one snapshot pull.
    const before = env.server.snapshotPullCount;

    // Now every delta pull 410s (snapshots still succeed).
    env.server.force410OnDelta = true;
    for (let i = 0; i < 6; i++) {
      await env.engine.pull();
      await env.flush();
    }

    // Exactly ONE additional snapshot (the first resync). Every pull
    // after that 410s on the delta and routes to exponential backoff —
    // no further full snapshots. Pre-fix this was 6 (one per pull).
    expect(env.server.snapshotPullCount - before).toBe(1);
  });

  // EMPTY-ENTITY RECONCILE GAP (pins observeEntity). A server row in an
  // entity the local replica has NEVER cached stays invisible: useQuery
  // reads the empty local store, a delta pull can't recover a row
  // created before the cursor, and the no-arg reconcile sweeps only
  // entities with ≥1 local row (store.entityNames()) — so it skips the
  // empty entity entirely. The user hit this as "I attached the domain
  // but the Domains list is empty"; clearing IndexedDB (cursor→0→
  // snapshot) was the only recovery. observeEntity (called by useQuery
  // on mount) adds the entity to the sweep + fires a one-shot fetch.
  test("observing an entity recovers a server row the local cache never had", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    // Client has rows for Note, but none for Domain.
    env.server.seed("Note", [{ id: "n1", title: "x" }]);
    await env.start();
    await env.flush();
    expect(env.engine.store.list("Domain")).toHaveLength(0);

    // A Domain row exists server-side but was never delivered to this
    // client (created on another surface / a missed insert). Inserted
    // after start so the initial snapshot didn't include it; poll
    // transport means no auto-delivery.
    env.server.insert("Domain", { id: "d1", host: "chat.example.com" });

    // A no-arg reconcile sweeps only entities with local rows (Note),
    // so it never touches Domain — the row stays invisible. The bug.
    await env.engine.reconcile(["Note"]);
    await env.flush();
    expect(env.engine.store.get("Domain", "d1")).toBeNull();

    // observeEntity (what useQuery now calls on mount) adds Domain to
    // the sweep and fires a one-shot scoped reconcile — the row appears
    // without a cache clear.
    env.engine.observeEntity("Domain");
    await env.flush();
    expect(env.engine.store.get("Domain", "d1")).not.toBeNull();
  });

  // TAIL-PULL DEADLOCK (pins index.ts:1310). When a delta pull reports
  // has_more (the catch-up exceeds the server's per-pull limit), pullInner
  // drains the tail by recursing. Pre-fix it called the PUBLIC pull(),
  // which re-enters the op queue under key "pull" and coalesces onto the
  // promise it's currently running inside → permanent self-deadlock that
  // bricks the whole pull path. Post-fix it recurses into pullInner().
  test("delta pull with has_more drains the tail without self-deadlocking", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "a" }]);
    await env.start();
    await env.flush();

    // A later change exists; the next delta pull reports has_more once,
    // forcing the tail recursion.
    env.server.insert("Note", { id: "n2", title: "b" });
    env.server.primeNextPullHasMore();

    // Must complete, not hang. Pre-fix the pull never resolves and the
    // race rejects with "pull deadlocked".
    const e = env;
    await Promise.race([
      e.engine.pull().then(() => e.flush()),
      new Promise((_, reject) =>
        setTimeout(() => reject(new Error("pull deadlocked")), 3000),
      ),
    ]);
    expect(env.engine.store.get("Note", "n2")).not.toBeNull();
  });

  // CATCH-UP PIPELINING (pins the pullInner fetch/apply overlap). A
  // multi-page delta catch-up used to serialize fetch page N → apply
  // page N → fetch page N+1, paying network + apply per page in SUM.
  // The pipelined loop derives the next `since` from each RESPONSE's
  // cursor and starts the next fetch while the previous page is still
  // applying, so per-page cost is max(network, apply). This test slows
  // applies down and asserts (a) a later page's fetch arrives at the
  // server WHILE an apply is still in flight, and (b) every page still
  // lands, in order, with nothing skipped.
  test("multi-page delta catch-up overlaps fetch with apply and drains completely", async () => {
    let deltaFetches = 0;
    let applyEnds = 0;
    let overlapped = false;
    env = createTestEnv({
      transport: "poll",
      beforePull: (_auth, since) => {
        if (since > 0) {
          deltaFetches++;
          // The serialized loop finishes apply k-1 BEFORE issuing
          // fetch k, so it always arrives with applyEnds == k-1. A
          // fetch arriving with fewer applies completed is the
          // pipeline overlap.
          if (deltaFetches >= 2 && applyEnds < deltaFetches - 1) {
            overlapped = true;
          }
        }
      },
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n0", title: "seed" }]);
    await env.start();
    await env.flush();

    // 30 changes behind, served 10 per page → a 3-page catch-up.
    for (let i = 1; i <= 30; i++) {
      env.server.insert("Note", { id: `n${i}`, title: `t${i}` });
    }
    env.server.deltaPageSize = 10;

    // Make applies observably slow so the overlap window is real.
    const store = env.engine.store as unknown as {
      applyChangesAsync: (c: unknown[]) => Promise<boolean>;
    };
    const realApply = store.applyChangesAsync.bind(store);
    store.applyChangesAsync = async (changes) => {
      await new Promise((r) => setTimeout(r, 25));
      const out = await realApply(changes);
      applyEnds++;
      return out;
    };

    await env.engine.pull();
    await env.flush();

    // Every page landed — first, middle, and last row all present.
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();
    expect(env.engine.store.get("Note", "n15")).not.toBeNull();
    expect(env.engine.store.get("Note", "n30")).not.toBeNull();
    // It really paginated (≥3 delta pages), and at least one later
    // fetch overlapped an in-flight apply. A serialized loop never
    // trips `overlapped` because each fetch waits for the apply.
    const deltaPulls = env.server.pullUrls.filter(
      (u) => !u.includes("since=0"),
    ).length;
    expect(deltaPulls).toBeGreaterThanOrEqual(3);
    expect(overlapped).toBe(true);
  });

  // WS LEAPFROG (pins the pullHold extension to delta pulls). A live WS
  // frame landing MID-catch-up used to apply immediately and advance the
  // cursor past the not-yet-pulled gap; when the pull then delivered the
  // gap events, the monotonic seq filter dropped them — silently missing
  // rows until a reconcile happened to sweep them. The hold buffers live
  // frames for the pull's duration and replays them (seq-filtered) after
  // it lands, so BOTH the gap rows and the live frame's row survive.
  test("a live event mid-catch-up cannot leapfrog the cursor past unapplied pages", async () => {
    let deltaFetches = 0;
    let engineRef: SyncEngine | null = null;
    env = createTestEnv({
      transport: "poll",
      beforePull: (_auth, since) => {
        if (since > 0) {
          deltaFetches += 1;
          // Mid-catch-up (page 2 of 3), a "live WS frame" with a far
          // newer seq arrives — exactly what onChangeEvent feeds into
          // enqueueApply. Pre-fix this applied instantly, advanced the
          // cursor to 10000, and pages 2–3 were filtered out on apply.
          if (deltaFetches === 2 && engineRef) {
            void (
              engineRef as unknown as {
                enqueueApply(c: unknown[]): Promise<void>;
              }
            ).enqueueApply([
              {
                seq: 10_000,
                entity: "Note",
                row_id: "live_1",
                kind: "insert",
                data: { id: "live_1", title: "live frame" },
                timestamp: "",
              },
            ]);
          }
        }
      },
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n0", title: "seed" }]);
    await env.start();
    await env.flush();
    engineRef = env.engine;
    // The frame comes from a connection that keeps the order: its number
    // skipping ahead is not a lost change.
    (engineRef as unknown as { connectionOrdered: boolean }).connectionOrdered = true;

    for (let i = 1; i <= 30; i++) {
      env.server.insert("Note", { id: `n${i}`, title: `t${i}` });
    }
    env.server.deltaPageSize = 10;

    await env.engine.pull();
    await env.flush();

    // Every gap page landed — including rows from the pages AFTER the
    // live frame arrived (pre-fix these were silently dropped).
    expect(env.engine.store.get("Note", "n15")).not.toBeNull();
    expect(env.engine.store.get("Note", "n25")).not.toBeNull();
    expect(env.engine.store.get("Note", "n30")).not.toBeNull();
    // And the held live frame itself replayed after the pull.
    expect(env.engine.store.get("Note", "live_1")).not.toBeNull();
  });

  // FAILED PULL, THEN A LIVE FRAME (pins `catchUpRequired`). The pull
  // fails (a 503 for an event the server cannot read, say) and its hold is
  // dropped. A live frame for the newest write then used to apply and move
  // the cursor past the events the pull never delivered: the next pull
  // started after them, and they never applied.
  test("a live frame after a failed pull does not move the cursor past the gap", async () => {
    env = createTestEnv({ transport: "poll", reconnectDelay: 60_000 });
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush();

    env.server.insert("Note", { id: "gap_1", title: "one" });
    env.server.insert("Note", { id: "gap_2", title: "two" });
    env.server.primeNextPullStatus(503);
    await env.engine.pull();
    await env.flush();
    expect(env.engine.store.get("Note", "gap_1")).toBeNull();

    // The live frame for the newest write.
    env.server.insert("Note", { id: "live", title: "live" });
    await (
      env.engine as unknown as { enqueueApply(c: unknown[]): Promise<void> }
    ).enqueueApply([
      {
        seq: env.server.currentSeq(),
        entity: "Note",
        row_id: "live",
        kind: "insert",
        data: { id: "live", title: "live" },
        timestamp: "",
      },
    ]);
    await env.flush();

    await env.engine.pull();
    await env.flush();
    expect(env.engine.store.get("Note", "gap_1")).not.toBeNull();
    expect(env.engine.store.get("Note", "gap_2")).not.toBeNull();
    expect(env.engine.store.get("Note", "live")).not.toBeNull();
  });

  // OFFLINE WRITES (pins the transient/permanent split in pushInner).
  // A push that fails with a NETWORK error (offline — fetch rejects, no
  // HTTP status) must keep the mutation `pending` and the optimistic
  // ghost intact, then re-send on reconnect. Pre-fix every transport
  // failure marked the mutation `failed` + rolled back the ghost, so an
  // offline insert vanished and was never re-sent.
  test("offline push keeps the mutation pending and the ghost intact (not failed)", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush();

    env.server.primeNextPushOutcome({ kind: "network" });
    const id = await env.engine.insert("Note", { title: "offline" });
    await env.flush();

    // Offline (network throw, no status): the ghost survives and the
    // mutation stays PENDING — not `failed`. Pre-fix it was marked failed
    // and the ghost rolled back, so the offline write vanished and (being
    // `failed`, not `pending`) was never re-sent. Pending is exactly what
    // makes the standard reconnect push re-ship it. (insert() returns the
    // ROW id; match the mutation by row_id, not its op_id.)
    expect(env.engine.store.get("Note", id)).not.toBeNull();
    const mine = env.engine.mutations.pending().filter((m) => m.change.row_id === id);
    expect(mine).toHaveLength(1);
    expect(mine[0]!.status).toBe("pending");
  });

  // FAILED UPDATE ROLLBACK (pins failPushedMutation update path). A
  // PERMANENT rejection (403) of an update must restore the row to its
  // pre-update value. Pre-fix only inserts rolled back; a rejected update
  // left the local row permanently wrong.
  test("a permanently-rejected update restores the prior value", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "original" }]);
    await env.start();
    await env.flush();

    env.server.primeNextPushOutcome({ kind: "status", status: 403 });
    await expect(
      env.engine.update("Note", "n1", { title: "edited" }),
    ).rejects.toMatchObject({ name: "MutationRejectedError" });
    await env.flush();

    const row = env.engine.store.get("Note", "n1") as { title?: string } | null;
    expect(row?.title).toBe("original");
  });

  // FAILED DELETE ROLLBACK (pins failPushedMutation delete path). A
  // rejected delete must bring the row back AND clear the optimistic
  // tombstone, so a later server insert of the same id isn't fenced out.
  // Pre-fix the row vanished and the tombstone blocked re-creation
  // forever.
  test("a permanently-rejected delete restores the row and un-fences it", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "keep" }]);
    await env.start();
    await env.flush();

    env.server.primeNextPushOutcome({ kind: "status", status: 403 });
    await expect(env.engine.delete("Note", "n1")).rejects.toMatchObject({
      name: "MutationRejectedError",
    });
    await env.flush();
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();

    // Un-fenced: a server insert of the same id now lands.
    env.server.insert("Note", { id: "n1", title: "server-updated" });
    await env.engine.pull();
    await env.flush();
    const row = env.engine.store.get("Note", "n1") as { title?: string } | null;
    expect(row?.title).toBe("server-updated");
  });

  // CROSS-IDENTITY MUTATION WIPE (pins resetReplica wipeMutations). An
  // identity flip (token / tenant change) must DROP the outgoing
  // identity's pending offline writes — replaying them under the new
  // session would attribute one user's writes to another. A same-user 410
  // RESYNC must KEEP them (they survive the snapshot refresh).
  test("an identity-flip reset wipes the outgoing identity's pending writes", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush();

    // Queue an offline write — network failure keeps it pending.
    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "draft" });
    await env.flush();
    const queue = (env.engine.mutations as unknown as { queue: Map<string, unknown> }).queue;
    expect(queue.size).toBeGreaterThan(0);

    // Identity flip → wipe.
    await env.engine.resetReplica({ wipeMutations: true });
    expect((env.engine.mutations as unknown as { queue: Map<string, unknown> }).queue.size).toBe(0);
  });

  // TRANSPORT CYCLE ON IDENTITY FLIP. The WS binds the bearer token at
  // connect time (subprotocol), so a socket opened as user A keeps
  // receiving A's fan-out after the tab signs in as B. The token-flip
  // path in pull() must close that socket and reconnect as B.
  test("an identity flip reconnects the WebSocket as the new identity", async () => {
    env = createTestEnv({ reconnectDelay: 1 });
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush(50);
    const before = env.transport.wsConnectCount();
    expect(before).toBeGreaterThan(0);

    // Sign in as a different user in the same tab and let the engine
    // notice on its next pull (what a real sign-in triggers).
    env.signIn({ userId: "u2" });
    await env.engine.pull();
    await env.flush(50);
    expect(env.transport.wsConnectCount()).toBeGreaterThan(before);

    // The live socket is now u2's: u2's fan-out lands, u1's does not.
    env.server.pushToUser("u2", {
      seq: env.server.nextSeqValue(),
      entity: "Note",
      row_id: "n-u2",
      kind: "insert",
      data: { id: "n-u2", title: "for u2" },
      timestamp: "",
    });
    env.server.pushToUser("u1", {
      seq: env.server.nextSeqValue(),
      entity: "Note",
      row_id: "n-u1",
      kind: "insert",
      data: { id: "n-u1", title: "for u1" },
      timestamp: "",
    });
    await env.flush(50);
    expect(env.engine.store.get("Note", "n-u2")).not.toBeNull();
    expect(env.engine.store.get("Note", "n-u1")).toBeNull();
  });

  test("a same-user 410 resync PRESERVES pending offline writes", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    await env.flush();

    env.server.primeNextPushOutcome({ kind: "network" });
    await env.engine.insert("Note", { title: "draft" });
    await env.flush();
    const before = (env.engine.mutations as unknown as { queue: Map<string, unknown> }).queue.size;
    expect(before).toBeGreaterThan(0);

    // 410 RESYNC path is the default (wipeMutations omitted) — KEEP writes.
    await env.engine.resetReplica();
    expect(
      (env.engine.mutations as unknown as { queue: Map<string, unknown> }).queue.size,
    ).toBe(before);
  });

  // Row-revoked envelope: server pushes `row-revoked` to a
  // subscriber whose read policy was revoked for a specific row.
  // The engine must drop the row from the local replica and
  // tombstone at the carried seq so racing stale WS frames don't
  // resurrect it. Pins index.ts:792-806 + handleRowRevocation.
  test("row-revoked envelope removes the local row", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();

    env.server.insert("Note", { id: "n1", title: "visible" });
    await env.flush(50);
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();

    env.server.pushToUser("u1", {
      type: "row-revoked",
      entity: "Note",
      row_id: "n1",
      seq: env.server.nextSeqValue(),
    });
    await env.flush(50);
    expect(env.engine.store.get("Note", "n1")).toBeNull();

    // Stale insert at lower seq must not resurrect the row.
    env.server.pushToUser("u1", {
      seq: 1,
      entity: "Note",
      row_id: "n1",
      kind: "insert",
      data: { id: "n1", title: "STALE" },
      timestamp: "",
    });
    await env.flush();
    expect(env.engine.store.get("Note", "n1")).toBeNull();
  });

  // Optimistic mutation survives reconcile (pins #150 / index.ts
  // comment naming `hydrated_offline_mutations_survive_startup_reconcile`).
  // A pending mutation must NOT be tombstoned by reconcile's
  // "local row missing from server snapshot" branch — push() will
  // ship it; until then, the local row is the canonical state.
  test("pending mutation survives a sweeping reconcile", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();

    // Optimistic insert — push will queue this op, server returns
    // ops:[] from our mock (success no-op), but the queue still
    // tracks the in-flight mutation until clearance. Reconcile
    // works on the server rows; the queued insert stays applied over them.
    const id = await env.engine.insert("Note", { title: "draft" });
    await env.flush();
    expect(env.engine.store.get("Note", id)).not.toBeNull();

    // Reconcile against a server that knows nothing about this row.
    await env.engine.reconcile(["Note"]);
    await env.flush();

    // The optimistic row survives: the removal pass only touches
    // server rows.
    expect(env.engine.store.get("Note", id)).not.toBeNull();
  });

  // Sign-out via the harness clears the resolved session AND the
  // replica. Pins the "tenant flips from X to null on signOut"
  // branch of refreshResolvedSession — resetReplica fires.
  test("signOut clears the resolved session and replica", async () => {
    env = createTestEnv({ visible: tenantScopedVisibility });
    env.server.seed("Recording", [{ id: "r1", orgId: "org-a" }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    await env.flush();
    expect(env.engine.store.list("Recording")).toHaveLength(1);
    expect(env.engine.resolvedSession().userId).toBe("u1");

    // signOut on the server side (revoke the token + broadcast),
    // then drop the local token. The engine refreshes its
    // session via the WS envelope; tenant flip X → null fires
    // resetReplica and a re-pull under the anonymous context.
    if (env.token) env.server.revoke(env.token);
    env.signOut();
    await env.engine.notifySessionChanged();
    await env.flush();

    expect(env.engine.resolvedSession().userId).toBeNull();
    expect(env.engine.resolvedSession().tenantId).toBeNull();
    expect(env.engine.store.list("Recording")).toHaveLength(0);
  });

  // Two visibility-change-style reconciles fired back-to-back must
  // produce EXACTLY ONE network round per entity. Stricter than
  // the previous "<= 2" bound, which would have passed even if
  // coalescing was broken. Pins the inFlightReconcile dedupe.
  test("back-to-back reconcile calls coalesce to a single fetch", async () => {
    // Poll transport: the WebSocket's on-connect full reconcile is a
    // separate op and could land inside the measured window.
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1" }]);
    await env.start();
    await env.flush();
    const before = env.transport.fetchCount();

    const p1 = env.engine.reconcile(["Note"]);
    const p2 = env.engine.reconcile(["Note"]);
    await Promise.all([p1, p2]);
    await env.flush();

    // Exactly one /api/entities/Note/cursor call should have fired.
    expect(env.transport.fetchCount() - before).toBe(1);
  });

  // Anonymous session pulls produce empty results under tenant-scoped
  // policy. Pins the "no session = no rows" baseline so future bugs
  // that accidentally leak public rows fail loudly.
  test("anonymous session sees nothing under tenant-scoped policy", async () => {
    env = createTestEnv({
      visible: (_e, rows, auth) =>
        auth.userId
          ? rows.filter((r) => (r as { orgId?: string }).orgId === auth.tenantId)
          : [],
    });
    env.server.seed("Recording", [{ id: "r1", orgId: "org-a" }]);
    // No signIn() — engine starts anonymous.
    await env.start();
    expect(env.engine.store.list("Recording")).toHaveLength(0);
  });

  // Token rotation preserves tenant (pins commit 8bb2b21c-style fix
  // for SessionStore::refresh). A user signs into org-a, then their
  // token is rotated (same user, fresh string). The resolved
  // session must still carry tenantId="org-a" — the rotation must
  // not silently downgrade to no-tenant.
  test("token rotation preserves the resolved tenant", async () => {
    env = createTestEnv({ visible: tenantScopedVisibility });
    env.server.seed("Recording", [{ id: "r1", orgId: "org-a" }]);
    env.signIn({ userId: "u1", tenantId: "org-a" });
    await env.start();
    await env.flush();
    expect(env.engine.resolvedSession().tenantId).toBe("org-a");

    // Mint a fresh token for the same user + tenant — the new
    // token replaces the old as the engine's currentToken.
    const fresh = env.server.signIn({ userId: "u1", tenantId: "org-a" });
    env.transport.setToken(fresh);
    await env.engine.notifySessionChanged();
    await env.flush();

    expect(env.engine.resolvedSession().userId).toBe("u1");
    expect(env.engine.resolvedSession().tenantId).toBe("org-a");
    // And the replica survives — token rotation must not wipe it.
    expect(env.engine.store.get("Recording", "r1")).not.toBeNull();
  });

  // SNAPSHOT-DROP RACE (pins the `snapshotHold` fence, TS F1). A live WS
  // event that lands DURING a from-zero snapshot fetch leapfrogs the
  // cursor: the event applies at seq S+1 first, so when the snapshot's
  // own rows (pinned at seq ≤ S) finally apply, the monotonic
  // `seq > cursor.last_seq` filter drops every one of them. The user's
  // whole replica vanishes for a beat (until the next reconcile),
  // because one concurrent broadcast raced the snapshot.
  //
  // The fix buffers live/broadcast applies in `snapshotHold` for the
  // duration of a from-zero pull, applies the snapshot first, then
  // flushes the held events in order — so the snapshot is never behind
  // the cursor when it lands. This reproduces the race deterministically
  // via a 410 (which forces a from-zero re-pull AFTER the WS is
  // connected) plus a `beforePull` hook that injects a higher-seq live
  // event right as the snapshot is being served.
  test("a live WS event during a from-zero snapshot doesn't drop the snapshot", async () => {
    let armed = false;
    let injected = false;
    env = createTestEnv({
      transport: "websocket",
      // Fires server-side just before the pull response is built. On the
      // armed from-zero re-pull, deliver a live insert for a DIFFERENT
      // row at a seq just past the snapshot — the exact interleave that
      // leapfrogs the cursor mid-fetch.
      beforePull: (_auth, since) => {
        if (since !== 0 || !armed || injected) return;
        injected = true;
        const liveSeq = env!.server.nextSeqValue() + 1; // > snapshot_seq
        env!.server.pushToUser("u1", {
          seq: liveSeq,
          entity: "Note",
          row_id: "n2",
          kind: "insert",
          data: { id: "n2", title: "live" },
          timestamp: "",
        });
      },
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Note", [{ id: "n1", title: "snapshot" }]);
    await env.start();
    await env.flush();
    // Baseline: the snapshot row is present and the WS is connected.
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();

    // Arm the injection, then force a from-zero re-pull via a 410. The
    // delta pull 410s → resetReplica wipes the replica → pullInner
    // re-pulls from seq=0. The beforePull hook injects the racing live
    // event while that snapshot is served.
    armed = true;
    env.server.primeNextPullStatus(410);
    await env.engine.pull();
    await env.flush();

    // The injection must actually have fired — otherwise the test is
    // vacuous (no race happened).
    expect(injected).toBe(true);
    // The snapshot row MUST survive even though a higher-seq live event
    // applied during the fetch. Pre-fix, n1 was dropped by the monotonic
    // cursor filter (cursor had already leapfrogged to the live seq).
    expect(env.engine.store.get("Note", "n1")).not.toBeNull();
    // ...and the racing live event is also present.
    expect(env.engine.store.get("Note", "n2")).not.toBeNull();
  });

  // STRANDED OFFLINE WRITES (pins the leader-path mutation drain, TS F3).
  // A write made offline is queued and persisted; on next boot the engine
  // hydrates it into the mutation queue. The hydrate runs PRE-election,
  // while `isMultiTabLeader` is still false — so the old startup push()
  // took the follower branch and broadcast the batch to a not-yet-running
  // orchestrator (a silent no-op). `onInitialLeader` only flips the flag;
  // nothing re-pushed. The offline write was stranded until an unrelated
  // mutation fired push() again — the yapless "recording I made on the
  // plane never uploaded until I recorded another one" class of bug.
  //
  // The fix drains the pending queue in the leader path, once election
  // has settled and we own the network. This test injects a hydrated-
  // style pending mutation BEFORE start() (persistence is off in the
  // harness, so this stands in for `mutations.hydrate()`), then asserts
  // start() actually shipped it to /api/sync/push with no further action.
  test("hydrated offline writes are pushed once leader-elected", async () => {
    // WS transport specifically: poll mode's `performPollTick` pushes on
    // every tick, which would mask the bug. In WS-only mode the sole
    // startup push is the leader-path drain — onConnected pulls but never
    // pushes — so this isolates exactly the path the fix restores.
    env = createTestEnv({ transport: "websocket" });
    env.signIn({ userId: "u1" });

    // An offline write rehydrated into the queue before the engine boots.
    env.engine.mutations.add({
      entity: "Note",
      row_id: "n1",
      kind: "insert",
      data: { id: "n1", title: "written offline" },
    }, undefined, "u1");
    // Mirror the optimistic row the offline write left in the replica.
    env.engine.store.applyChange({
      seq: 0,
      entity: "Note",
      row_id: "n1",
      kind: "insert",
      data: { id: "n1", title: "written offline" },
      timestamp: "",
    });
    expect(env.engine.mutations.pending()).toHaveLength(1);
    expect(env.server.receivedPushKeys).not.toContain("Note/n1");

    await env.start();
    await env.flush();

    // The leader must have drained THIS write to the server with no extra
    // user action. Asserting the specific op key (not just "a push
    // happened") keeps the test robust against a stray retry timer from
    // an unrelated engine firing against the shared fetch mock. Pre-fix
    // Note/n1 never reached the server — the startup push was a no-op
    // follower broadcast and nothing re-pushed.
    expect(env.server.receivedPushKeys).toContain("Note/n1");
  });

  // Pins: the snapshot_after continuation cursor must be appended to the pull
  // URL VERBATIM. The server returns it already URL-encoded; the client used to
  // run it back through URLSearchParams, double-encoding it. The server's single
  // url_decode then left it encoded, serde_json::from_str failed, the resume was
  // ignored, and the snapshot restarted from row 0 on EVERY page — an infinite
  // re-snapshot loop (and egress storm) for any synced table past one page
  // (SNAPSHOT_BATCH_LIMIT rows). Reproduced live on the 10k-product store demo.
  test("snapshot pagination echoes the cursor verbatim (no double-encode loop)", async () => {
    env = createTestEnv();
    // The real server's cursor: url_encode(JSON) — full of %-escapes.
    const cursor = "%7B%22a%22%3A%22r1%22%2C%22e%22%3A%22Recording%22%2C%22s%22%3A1%7D";
    env.server.primeSnapshotAfter(cursor);

    await env.start();

    const snapshotPulls = env.server.pullUrls.filter((u) => u.includes("since=0"));
    // Page 1 (no cursor) + page 2 (resume) — BOUNDED. A regressed engine would
    // loop forever on page 1; the mock terminates the resume so this stays a
    // fast assertion instead of a hang.
    expect(snapshotPulls.length).toBeGreaterThanOrEqual(2);
    expect(snapshotPulls.length).toBeLessThan(6);

    const resume = snapshotPulls.find((u) => u.includes("snapshot_after="));
    expect(resume).toBeDefined();
    const sent = resume!.split("snapshot_after=")[1]!.split("&")[0];
    // VERBATIM. Double-encoding would have produced `%2522`/`%257B`.
    expect(sent).toBe(cursor);
    expect(sent).not.toContain("%2522");
  });
});
