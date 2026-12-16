// A tab opened after the leader has started drops its own /api/auth/me
// answer and waits for the leader's session. The leader sends it when the
// tab asks for its status; without it `sessionResolved()` stays false and
// an auth gate in that tab shows a loading state forever.

import { afterEach, expect, test } from "bun:test";
import { SyncEngine } from "./index";
import { createTestEnv, type TestEnv } from "./test-harness";

let env: TestEnv | null = null;
let late: SyncEngine | null = null;

afterEach(async () => {
  late?.stop();
  late = null;
  if (env) {
    await env.dispose();
    env = null;
  }
});

test("a tab opened after the leader started gets the resolved session", async () => {
  env = createTestEnv({ transport: "poll", multiTab: true, appName: "late-tab" });
  env.signIn({ userId: "u1" });
  await env.start();
  expect(env.engine.sessionResolved()).toBe(true);

  late = new SyncEngine({
    baseUrl: "http://test.invalid",
    appName: "late-tab",
    persist: false,
    storage: (env.engine as unknown as { storage: never }).storage,
    transport: "poll",
    multiTab: true,
  });
  await late.start();
  const deadline = Date.now() + 3000;
  while (!late.sessionResolved() && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 25));
  }
  expect(late.sessionResolved()).toBe(true);
  expect(late.resolvedSession().userId).toBe("u1");
});
