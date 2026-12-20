// `reconcile(entities)` on a follower tab. Only the leader fetches, so the
// follower asks the leader, and the leader reconciles the entities (with
// retries) and broadcasts the result. Before, a follower's call did nothing,
// so rows that became readable without a change event (a teammate who just
// joined a team sees the team's existing rows) stayed missing in that tab.

import { afterEach, describe, expect, test } from "bun:test";

import { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

type Internal = {
  isMultiTabLeader: boolean;
  broadcastToTabs(payload: unknown): void;
  orchestrator: { handleMessage(msg: unknown, from: string): void };
};

describe("reconcile on a follower tab", () => {
  let env: TestEnv | null = null;
  afterEach(async () => {
    if (env) await env.dispose();
    env = null;
  });

  test("a follower sends the entities to the leader", async () => {
    env = createTestEnv();
    env.signIn({ userId: "u1" });
    await env.start();
    const engine = env.engine as unknown as Internal;
    engine.isMultiTabLeader = false;
    const sent: unknown[] = [];
    const original = engine.broadcastToTabs.bind(engine);
    engine.broadcastToTabs = (payload: unknown) => {
      sent.push(payload);
      original(payload);
    };

    await env.engine.reconcile(["Request", "Member"]);

    expect(sent).toContainEqual({
      type: "reconcile-request",
      entities: ["Request", "Member"],
      request: expect.any(String),
    });
  });

  test("the leader fetches the entities a follower asked for", async () => {
    let joined = false;
    env = createTestEnv({
      transport: "poll",
      // The rows exist before the user joins; joining makes them readable
      // without a change event.
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start(); // solo, so this engine is the leader
    await env.flush();
    expect(env.engine.store.list("Request")).toHaveLength(0);

    joined = true;
    (env.engine as unknown as Internal).orchestrator.handleMessage(
      { type: "reconcile-request", entities: ["Request"] },
      "follower-tab",
    );
    await env.flush(1_500);

    expect(env.engine.store.get("Request", "r1")).not.toBeNull();
  });

  test("the leader retries a fetch that failed", async () => {
    let joined = false;
    let failures = 1;
    env = createTestEnv({
      transport: "poll",
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
      beforeListEntityRows: (entity) => {
        if (entity === "Request" && joined && failures > 0) {
          failures -= 1;
          throw new Error("the server is down");
        }
      },
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();
    await env.flush();

    joined = true;
    (env.engine as unknown as Internal).orchestrator.handleMessage(
      { type: "reconcile-request", entities: ["Request"] },
      "follower-tab",
    );
    await env.flush(2_500);

    expect(failures).toBe(0);
    expect(env.engine.store.get("Request", "r1")).not.toBeNull();
  });

  test("a follower ignores a request from another follower", async () => {
    let fetches = 0;
    env = createTestEnv({
      beforeListEntityRows: (entity) => {
        if (entity === "Request") fetches += 1;
      },
    });
    env.signIn({ userId: "u1" });
    await env.start();
    const engine = env.engine as unknown as Internal & {
      orchestrator: { _isLeader: boolean };
    };
    engine.isMultiTabLeader = false;
    engine.orchestrator._isLeader = false;
    const before = fetches;
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"] }, "other-tab");
    await env.flush(500);
    expect(fetches).toBe(before);
  });
});

/** A second tab of the app in `env`: same storage, same channel. */
function openTab(env: TestEnv, appName: string): SyncEngine {
  return new SyncEngine({
    baseUrl: "http://test.invalid",
    appName,
    persist: false,
    storage: (env.engine as unknown as { storage: never }).storage,
    transport: "poll",
    reconcileMinIntervalMs: 0,
    multiTab: true,
  });
}

function isLeader(engine: SyncEngine): boolean {
  return (engine as unknown as Internal).isMultiTabLeader;
}

async function until(what: string, done: () => boolean, ms = 5_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!done()) {
    if (Date.now() > deadline) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

describe("reconcile on a follower tab, with two tabs", () => {
  let env: TestEnv | null = null;
  const tabs: SyncEngine[] = [];
  afterEach(async () => {
    for (const tab of tabs) tab.stop();
    tabs.length = 0;
    if (env) await env.dispose();
    env = null;
  });

  test("the follower gets rows the leader already has", async () => {
    let joined = false;
    const appName = `follower-reconcile-${Math.random()}`;
    env = createTestEnv({
      transport: "poll",
      multiTab: true,
      appName,
      // r2 becomes readable when the user joins, with no change event.
      visible: (entity, rows) =>
        entity === "Request" && !joined ? rows.filter((r) => r.id !== "r2") : rows,
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [
      { id: "r1", title: "Monitor" },
      { id: "r2", title: "Laptop" },
    ]);
    await env.start();
    expect(isLeader(env.engine)).toBe(true);
    expect(env.engine.store.get("Request", "r1")).not.toBeNull();

    const follower = openTab(env, appName);
    tabs.push(follower);
    await follower.start();
    expect(isLeader(follower)).toBe(false);
    // The follower opened after the leader had r1 and missed it.
    expect(follower.store.get("Request", "r1")).toBeNull();

    joined = true;
    await follower.reconcile(["Request"]);
    await until(
      "the follower has both rows",
      () => follower.store.get("Request", "r1") !== null && follower.store.get("Request", "r2") !== null,
    );
    expect(env.engine.store.get("Request", "r2")).not.toBeNull();
  });

  test("reconcileAndWait in a follower resolves once the rows are in its replica", async () => {
    let joined = false;
    const appName = `follower-reconcile-${Math.random()}`;
    env = createTestEnv({
      transport: "poll",
      multiTab: true,
      appName,
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();
    const follower = openTab(env, appName);
    tabs.push(follower);
    await follower.start();
    expect(isLeader(follower)).toBe(false);
    joined = true;
    const loaded = await follower.reconcileAndWait(["Request"]);
    expect(loaded).toBe(true);
    expect(follower.store.get("Request", "r1")).not.toBeNull();
  });

  test("a request survives the leader closing before it answers", async () => {
    let joined = false;
    const appName = `follower-reconcile-${Math.random()}`;
    env = createTestEnv({
      transport: "poll",
      multiTab: true,
      appName,
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();

    const follower = openTab(env, appName);
    tabs.push(follower);
    await follower.start();
    expect(isLeader(follower)).toBe(false);
    // A change the follower gets from the leader, so its cursor is not
    // zero and its pull as the next leader sends no snapshot.
    env.server.insert("Note", { id: "n1", body: "hello" });
    await env.engine.pull();
    await until("the follower has n1", () => follower.store.get("Note", "n1") !== null);

    joined = true;
    await follower.reconcile(["Request"]);
    // The leader closes inside its debounce, before it fetches.
    env.engine.stop();
    await until("the follower becomes the leader", () => isLeader(follower));
    await until("the follower has r1", () => follower.store.get("Request", "r1") !== null);
  });

  test("a request is sent again to a new leader that is another tab", async () => {
    let joined = false;
    const appName = `follower-reconcile-${Math.random()}`;
    env = createTestEnv({
      transport: "poll",
      multiTab: true,
      appName,
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();

    const other = openTab(env, appName);
    tabs.push(other);
    await other.start();
    const requester = openTab(env, appName);
    tabs.push(requester);
    await requester.start();
    env.server.insert("Note", { id: "n1", body: "hello" });
    await env.engine.pull();
    await until(
      "both followers have n1",
      () => other.store.get("Note", "n1") !== null && requester.store.get("Note", "n1") !== null,
    );
    // The election picks the tab that started first, so the other follower
    // becomes the leader, and the requester sends its request again.
    const internal = requester as unknown as Internal;
    const forwarded: unknown[] = [];
    const send = internal.broadcastToTabs.bind(requester);
    internal.broadcastToTabs = (payload: unknown) => {
      forwarded.push(payload);
      send(payload);
    };

    joined = true;
    await requester.reconcile(["Request"]);
    env.engine.stop();
    await until("the other follower becomes the leader", () => isLeader(other));
    await until("the requester has r1", () => requester.store.get("Request", "r1") !== null);
    expect(isLeader(requester)).toBe(false);
    const requests = forwarded.filter((m) => (m as { type?: string }).type === "reconcile-request");
    expect(requests.length).toBe(2);
  });
});

describe("follower reconcile requests, answers and hand-over", () => {
  let env: TestEnv | null = null;
  const tabs: SyncEngine[] = [];
  const realFetch = globalThis.fetch;
  afterEach(async () => {
    globalThis.fetch = realFetch;
    for (const tab of tabs) tab.stop();
    tabs.length = 0;
    if (env) await env.dispose();
    env = null;
  });

  /** A started leader whose broadcasts are recorded in `sent`. */
  async function leader(): Promise<{ engine: Internal; sent: Array<Record<string, unknown>> }> {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();
    const engine = env.engine as unknown as Internal;
    const sent: Array<Record<string, unknown>> = [];
    engine.broadcastToTabs = (payload: unknown) => {
      sent.push(payload as Record<string, unknown>);
    };
    return { engine, sent };
  }

  /** Answer the Request entity's reconcile fetch with `status`. */
  function failRequestFetch(status: number): void {
    const serve = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/entities/Request/cursor")) {
        return new Response(JSON.stringify({ error: { code: "X", message: "x" } }), { status });
      }
      return serve(input, init);
    }) as typeof fetch;
  }

  test("an entity the server removed answers the request with no rows", async () => {
    const { engine, sent } = await leader();
    failRequestFetch(404);
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"], request: "q1" }, "tab-2");
    await env!.flush(1_500);
    expect(sent).toContainEqual(
      expect.objectContaining({ type: "reconciled-full", entity: "Request", rows: [], requests: ["q1"] }),
    );
  });

  test("a fetch that would fail again answers the request as failed", async () => {
    const { engine, sent } = await leader();
    failRequestFetch(400);
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"], request: "q1" }, "tab-2");
    await env!.flush(1_500);
    expect(sent).toContainEqual({ type: "reconcile-failed", entity: "Request", requests: ["q1"] });
  });

  test("a follower stops asking once the leader reports the fetch failed", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    const engine = env.engine as unknown as Internal & {
      orchestrator: { _isLeader: boolean };
      reconcileRequests: Map<string, Set<string>>;
    };
    engine.isMultiTabLeader = false;
    engine.orchestrator._isLeader = false;
    const sent: Array<Record<string, unknown>> = [];
    engine.broadcastToTabs = (payload: unknown) => {
      sent.push(payload as Record<string, unknown>);
    };
    await env.engine.reconcile(["Request"]);
    const request = sent.find((m) => m.type === "reconcile-request")?.request;
    expect(engine.reconcileRequests.size).toBe(1);
    engine.orchestrator.handleMessage({ type: "reconcile-failed", entity: "Request", requests: [request] }, "leader");
    expect(engine.reconcileRequests.size).toBe(0);
  });

  test("a leader that loses the lead while it applies the rows does not send them", async () => {
    const { engine, sent } = await leader();
    // r2 is new to this replica, so the apply writes it, and the write
    // is where this tab loses the lead.
    env!.server.seed("Request", [{ id: "r2", title: "Laptop" }]);
    const store = (env!.engine as unknown as { store: { _persistFn: unknown } }).store;
    store._persistFn = async () => {
      engine.isMultiTabLeader = false;
      return true;
    };
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"], request: "q1" }, "tab-2");
    await env!.flush(1_500);
    expect(sent.filter((m) => m.type === "reconciled-full")).toEqual([]);
  });

  test("a request made before the first election reaches the leader", async () => {
    let joined = false;
    const appName = `follower-reconcile-${Math.random()}`;
    env = createTestEnv({
      transport: "poll",
      multiTab: true,
      appName,
      visible: (entity, rows) => (entity === "Request" && !joined ? [] : rows),
    });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();

    const follower = openTab(env, appName);
    tabs.push(follower);
    joined = true;
    await follower.reconcile(["Request"]);
    await follower.start();
    expect(isLeader(follower)).toBe(false);
    await until("the follower has r1", () => follower.store.get("Request", "r1") !== null);
  });

  /** Hold the Request entity's reconcile fetches until `release` is
   *  called, then answer each with `status`. `count` is the number of
   *  fetches started. */
  function holdRequestFetch(status: number): { count: () => number; release: () => void; started: () => boolean } {
    const serve = globalThis.fetch;
    let fetches = 0;
    let open: () => void = () => {};
    let released = false;
    const gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/entities/Request/cursor")) {
        fetches += 1;
        if (!released) await gate;
        return new Response(JSON.stringify({ error: { code: "X", message: "x" } }), { status });
      }
      return serve(input, init);
    }) as typeof fetch;
    return {
      count: () => fetches,
      started: () => fetches > 0,
      release: () => {
        released = true;
        open();
      },
    };
  }

  test("an empty answer keeps a row that a change event wrote during the fetch", async () => {
    const { engine, sent } = await leader();
    const fetch404 = holdRequestFetch(404);
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"], request: "q1" }, "tab-2");
    await until("the fetch starts", fetch404.started);
    const internal = env!.engine as unknown as {
      cursor: { last_seq: number };
      enqueueApply(changes: unknown[], target?: unknown, opts?: { fromBroadcast?: boolean }): Promise<void>;
    };
    const seq = internal.cursor.last_seq + 1;
    void internal.enqueueApply(
      [{ seq, entity: "Request", row_id: "r9", kind: "insert", data: { id: "r9", title: "Desk" }, timestamp: new Date().toISOString() }],
      undefined,
      { fromBroadcast: true },
    );
    await env!.flush();
    fetch404.release();
    await until("the request is answered", () => sent.some((m) => m.type === "reconciled-full"));
    await env!.flush();
    expect(env!.engine.store.get("Request", "r9")).not.toBeNull();
    expect(sent.find((m) => m.type === "reconciled-full")).toMatchObject({ rows: [], touched: ["r9"], requests: ["q1"] });
  });

  test("a failed fetch that spans a session change is fetched again", async () => {
    const { engine, sent } = await leader();
    const harnessFetch = globalThis.fetch;
    const fetch400 = holdRequestFetch(400);
    engine.orchestrator.handleMessage({ type: "reconcile-request", entities: ["Request"], request: "q1" }, "tab-2");
    await until("the fetch starts", fetch400.started);
    // The session changes while the fetch runs, so its answer is for the
    // session before.
    const session = (env!.engine as unknown as { session: { signature(): string } }).session;
    const signature = session.signature.bind(session);
    session.signature = () => `${signature()}|changed`;
    globalThis.fetch = harnessFetch;
    fetch400.release();
    await until("the request is answered", () => sent.some((m) => m.type === "reconciled-full"), 5_000);
    expect(sent).not.toContainEqual(expect.objectContaining({ type: "reconcile-failed" }));
    expect(sent.find((m) => m.type === "reconciled-full")).toMatchObject({ entity: "Request", requests: ["q1"] });
  });

  test("reconcileAndWait in the leader reports whether the fetch succeeded", async () => {
    await leader();
    expect(await env!.engine.reconcileAndWait(["Request"])).toBe(true);
    failRequestFetch(400);
    expect(await env!.engine.reconcileAndWait(["Request"])).toBe(false);
  });

  test("a request sent again while its fetch runs is fetched and answered once", async () => {
    const { engine, sent } = await leader();
    const fetch400 = holdRequestFetch(400);
    const request = { type: "reconcile-request", entities: ["Request"], request: "q1" };
    engine.orchestrator.handleMessage(request, "tab-2");
    await until("the fetch starts", fetch400.started);
    // tab-2 sends its open requests again after an election.
    engine.orchestrator.handleMessage(request, "tab-2");
    await env!.flush(1_500);
    fetch400.release();
    await until("the request is answered", () => sent.some((m) => m.type === "reconcile-failed"));
    // And once more after the answer, before tab-2 read it.
    engine.orchestrator.handleMessage(request, "tab-2");
    await env!.flush(1_500);
    expect(fetch400.count()).toBe(1);
    expect(sent.filter((m) => m.type === "reconcile-failed")).toHaveLength(1);
  });

  test("a tab that takes the lead and loses it before it fetched sends its requests on", async () => {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    await env.start();
    const engine = env.engine as unknown as Internal & {
      takeOwnReconcileRequests(): void;
      onMultiTabDemoted(): void;
    };
    engine.isMultiTabLeader = false;
    await env.engine.reconcile(["Request"]);
    // Promoted, then demoted before the queued fetch ran.
    engine.isMultiTabLeader = true;
    engine.takeOwnReconcileRequests();
    engine.isMultiTabLeader = false;
    const sent: Array<Record<string, unknown>> = [];
    engine.broadcastToTabs = (payload: unknown) => {
      sent.push(payload as Record<string, unknown>);
    };
    engine.onMultiTabDemoted();
    expect(sent).toContainEqual({
      type: "reconcile-request",
      entities: ["Request"],
      request: expect.any(String),
    });
  });
});
