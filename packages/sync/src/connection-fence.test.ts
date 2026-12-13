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
