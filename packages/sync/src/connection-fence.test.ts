// A new live connection holds its frames until a pull that started after
// the server's `sync-ready` frame has landed. A change committed between
// an earlier pull and the socket's registration must still arrive, and a
// live frame must never move the cursor past a change the replica lacks.

import { afterEach, expect, test } from "bun:test";
import { createTestEnv, type TestEnv } from "./test-harness";

let env: TestEnv | null = null;
afterEach(async () => {
  if (env) {
    await env.dispose();
    env = null;
  }
});

function cursorOf(e: TestEnv): number {
  return (e.engine as unknown as { cursor: { last_seq: number } }).cursor.last_seq;
}

/** A promise and the function that resolves it. */
function gate(): { promise: Promise<void>; open: () => void } {
  let open!: () => void;
  const promise = new Promise<void>((r) => {
    open = r;
  });
  return { promise, open };
}

test("a change committed before the socket registers still arrives", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();

  // The socket is open but not registered: this change is not sent on it.
  env.server.insert("Todo", { id: "t10", title: "before registration" });
  await env.flush();

  registration.open();
  await env.flush();
  env.server.insert("Todo", { id: "t11", title: "after registration" });
  await env.flush();

  expect(env.engine.store.get("Todo", "t10")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t11")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a server without sync-ready still syncs after the wait", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.server.sendsSyncReady = false;
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();
  env.server.insert("Todo", { id: "t1", title: "live" });
  await env.flush();
  // Held until the connection's pull, which waits for sync-ready.
  expect(env.engine.store.get("Todo", "t1")).toBeNull();
  await new Promise((r) => setTimeout(r, 2_200));
  await env.flush();
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a failed connection pull keeps live frames from moving the cursor", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();
  const before = cursorOf(env);

  env.server.insert("Todo", { id: "t1", title: "missed by the socket" });
  env.server.primeNextPullStatus(503);
  registration.open();
  await env.flush();
  // The connection pull failed. A later live frame must not apply.
  env.server.insert("Todo", { id: "t2", title: "live" });
  await env.flush();
  expect(env.engine.store.get("Todo", "t2")).toBeNull();
  expect(cursorOf(env)).toBe(before);

  // The retry delivers both.
  await env.engine.pull();
  await env.flush();
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("an unreadable frame stops later frames until a pull catches up", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();

  // The client cannot read the frame for t1.
  const slowPull = gate();
  env.server.setBeforePull(() => slowPull.promise);
  env.server.corruptNextBroadcast = true;
  env.server.insert("Todo", { id: "t1", title: "lost on the wire" });
  // A later change arrives intact while the catch-up pull is out.
  env.server.insert("Todo", { id: "t2", title: "later" });
  await env.flush();
  expect(env.engine.store.get("Todo", "t2")).toBeNull();

  slowPull.open();
  await env.flush();
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a hold that passes its limit catches up instead", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();

  // After the connection pull reads the log, more frames arrive than
  // the hold keeps. The pull's answer does not have them.
  env.server.afterPull = () => {
    env!.server.afterPull = null;
    for (let i = 0; i < 10_050; i++) {
      env!.server.insert("Todo", { id: `t${i}` });
    }
  };
  registration.open();
  await env.flush(200);
  expect(env.engine.store.list("Todo").length).toBe(10_050);
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("sync-ready that arrives after the wait ran out fences again", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  // The wait runs out and its pull finishes before the server registers
  // the socket.
  await new Promise((r) => setTimeout(r, 2_200));
  await env.flush();
  // Reaches neither that pull nor the socket.
  env.server.insert("Todo", { id: "t1", title: "between" });
  registration.open();
  await env.flush();
  env.server.insert("Todo", { id: "t2", title: "after registration" });
  await env.flush();
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a pull that started before an unreadable frame does not lift the fence", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  await env.engine.start();
  await env.flush();
  // After a pull reads the log, t1's frame arrives unreadable and t2's
  // arrives intact, both before that pull's answer.
  env.server.afterPull = () => {
    env!.server.afterPull = null;
    env!.server.corruptNextBroadcast = true;
    env!.server.insert("Todo", { id: "t1", title: "lost on the wire" });
    env!.server.insert("Todo", { id: "t2", title: "later" });
  };
  await env.engine.pull();
  await env.flush(50);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a stopped engine starts no further connection pull", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();
  // A pull is out when sync-ready arrives, so the connection needs a
  // second one.
  const slowPull = gate();
  env.server.setBeforePull(() => slowPull.promise);
  const running = env.engine.pull();
  await env.flush();
  registration.open();
  await env.flush();
  const before = env.server.pullUrls.length;
  env.engine.stop();
  env.server.setBeforePull(undefined);
  slowPull.open();
  await running;
  await env.flush(50);
  expect(env.server.pullUrls.length).toBe(before);
});

/** Count calls to the engine's reconcile. */
function countReconciles(e: TestEnv): { count: number } {
  const counter = { count: 0 };
  const engine = e.engine as unknown as { reconcile: () => Promise<void> };
  const inner = engine.reconcile.bind(engine);
  engine.reconcile = () => {
    counter.count += 1;
    return inner();
  };
  return counter;
}

/** Make the automatic reconcile due on the next connection. */
function reconcileDue(e: TestEnv): void {
  (e.engine as unknown as { sweepNeeded: boolean }).sweepNeeded = true;
}

/** Run `hook` before pull number `n` from now (1 = the next pull). */
function onPull(e: TestEnv, n: number, hook: () => Promise<void> | void): void {
  let calls = 0;
  e.server.setBeforePull(() => {
    calls += 1;
    if (calls === n) return hook();
  });
}

test("a connection replaced during its pull does not reconcile", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  env.server.insert("Todo", { id: "t1" });
  await env.engine.start();
  await env.flush();
  await env.engine.enterBackground();
  reconcileDue(env);
  const reconciles = countReconciles(env);
  // Pull 1 is the foreground pull; pull 2 is the connection's.
  const slowPull = gate();
  onPull(env, 2, () => slowPull.promise);
  await env.engine.enterForeground();
  await env.flush();
  // The connection's pull is out; the app goes away again.
  await env.engine.enterBackground();
  slowPull.open();
  await env.flush(50);
  expect(reconciles.count).toBe(0);
});

test("a failed connection pull reconciles after the retry lands", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  env.server.insert("Todo", { id: "t1" });
  await env.engine.start();
  await env.flush();
  await env.engine.enterBackground();
  reconcileDue(env);
  const reconciles = countReconciles(env);
  // The connection's pull (the second) fails.
  onPull(env, 1, () => env!.server.primeNextPullStatus(503));
  await env.engine.enterForeground();
  await env.flush();
  expect(reconciles.count).toBe(0);
  await env.engine.pull();
  await env.flush(50);
  expect(reconciles.count).toBe(1);
});

test("sync-ready that arrives while the fallback pull is out pulls again", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();
  // The wait runs out. After its pull reads the log, a change commits
  // and then the server registers the socket, before the pull answers.
  env.server.afterPull = async () => {
    env!.server.afterPull = null;
    env!.server.insert("Todo", { id: "t1", title: "between" });
    registration.open();
    await new Promise((r) => setTimeout(r, 20));
  };
  await new Promise((r) => setTimeout(r, 2_200));
  await env.flush(50);
  env.server.insert("Todo", { id: "t2", title: "after registration" });
  await env.flush();
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
  expect(cursorOf(env)).toBe(env.server.currentSeq());
});

test("a pull that stops before the last page does not lift the fence", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  // A cursor above 0, so later pulls are delta pulls.
  env.server.insert("Todo", { id: "t0" });
  await env.engine.start();
  await env.flush();
  env.server.stuckPulls = true;
  env.server.corruptNextBroadcast = true;
  env.server.insert("Todo", { id: "t1", title: "lost on the wire" });
  await env.flush(50);
  env.server.insert("Todo", { id: "t2", title: "later" });
  await env.flush(50);
  expect(env.engine.store.get("Todo", "t2")).toBeNull();
  expect(cursorOf(env)).toBeLessThan(env.server.currentSeq() - 1);
  env.server.stuckPulls = false;
  await env.engine.pull();
  await env.flush(50);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
  expect(env.engine.store.get("Todo", "t2")).toBeTruthy();
});

test("a pull already out when the connection pull fails is followed by one that lifts the fence", async () => {
  env = createTestEnv({ transport: "websocket", reconnectDelay: 60_000 });
  env.signIn({ userId: "u1" });
  const registration = gate();
  env.server.registrationGate = registration.promise;
  await env.engine.start();
  await env.flush();
  // The connection's pull fails. Another pull starts before the failure
  // is handled (and cancels the failed pull's retry); it reads the log
  // slowly.
  const engine = env.engine as unknown as {
    pullStartedAfter: (mark: number, live: () => boolean) => Promise<boolean>;
  };
  const inner = engine.pullStartedAfter.bind(env.engine);
  const slowPull = gate();
  engine.pullStartedAfter = async (mark, live) => {
    engine.pullStartedAfter = inner;
    const ok = await inner(mark, live);
    onPull(env!, 1, () => slowPull.promise);
    void env!.engine.pull();
    await new Promise((r) => setTimeout(r, 10));
    return ok;
  };
  env.server.primeNextPullStatus(503);
  registration.open();
  await env.flush(50);
  slowPull.open();
  await env.flush(50);
  env.server.insert("Todo", { id: "t1", title: "live" });
  await env.flush(50);
  expect(env.engine.store.get("Todo", "t1")).toBeTruthy();
});
