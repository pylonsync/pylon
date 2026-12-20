// `reconcile(entities)` on a follower tab. Only the leader fetches, so the
// follower asks the leader, and the leader reconciles the entities (with
// retries) and broadcasts the result. Before, a follower's call did nothing,
// so rows that became readable without a change event (a teammate who just
// joined a team sees the team's existing rows) stayed missing in that tab.

import { afterEach, describe, expect, test } from "bun:test";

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

    expect(sent).toContainEqual({ type: "reconcile-request", entities: ["Request", "Member"] });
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
