// The leader's reconcile when the session changes or a change event writes a
// row while a fetch runs.

import { afterEach, describe, expect, test } from "bun:test";

import { createTestEnv, type TestEnv } from "./test-harness";

type Outcome = { done: string[]; skipped: string[]; failed: string[] };
type Internal = {
  reconcileInner(entities?: string[]): Promise<Outcome>;
  session: { signature(): string };
  cursor: { last_seq: number };
  enqueueApply(changes: unknown[], target?: unknown, opts?: { fromBroadcast?: boolean }): Promise<void>;
  enqueueReconcilePlan(...args: unknown[]): Promise<void>;
  chainApply(step: () => Promise<void>): Promise<void>;
};

async function until(what: string, done: () => boolean, ms = 5_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!done()) {
    if (Date.now() > deadline) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

describe("reconcile across a session change or a change event", () => {
  let env: TestEnv | null = null;
  const realFetch = globalThis.fetch;
  afterEach(async () => {
    globalThis.fetch = realFetch;
    if (env) await env.dispose();
    env = null;
  });

  async function leader(): Promise<Internal> {
    env = createTestEnv({ transport: "poll" });
    env.signIn({ userId: "u1" });
    env.server.seed("Request", [{ id: "r1", title: "Monitor" }]);
    await env.start();
    await env.flush();
    return env.engine as unknown as Internal;
  }

  /** Hold the Request entity's reconcile fetches until `release` is called,
   *  then answer each with `status`. */
  function holdRequestFetch(status: number): { started: () => boolean; release: () => void } {
    const serve = globalThis.fetch;
    let fetches = 0;
    let open: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/api/entities/Request/cursor")) {
        fetches += 1;
        await gate;
        return new Response(JSON.stringify({ error: { code: "X", message: "x" } }), { status });
      }
      return serve(input, init);
    }) as typeof fetch;
    return { started: () => fetches > 0, release: () => open() };
  }

  function changeSession(engine: Internal): void {
    const signature = engine.session.signature.bind(engine.session);
    engine.session.signature = () => `${signature()}|changed`;
  }

  test("a dropped entity keeps a row that a change event wrote during the fetch", async () => {
    const engine = await leader();
    expect(env!.engine.store.get("Request", "r1")).not.toBeNull();
    const fetch404 = holdRequestFetch(404);
    const outcome = engine.reconcileInner(["Request"]);
    await until("the fetch starts", fetch404.started);
    void engine.enqueueApply(
      [
        {
          seq: engine.cursor.last_seq + 1,
          entity: "Request",
          row_id: "r9",
          kind: "insert",
          data: { id: "r9", title: "Desk" },
          timestamp: new Date().toISOString(),
        },
      ],
      undefined,
      { fromBroadcast: true },
    );
    await env!.flush();
    fetch404.release();

    expect(await outcome).toMatchObject({ done: [], skipped: ["Request"] });
    await env!.flush();
    expect(env!.engine.store.get("Request", "r1")).toBeNull();
    expect(env!.engine.store.get("Request", "r9")).not.toBeNull();
  });

  test("a dropped entity keeps a row whose change event waited in the apply queue", async () => {
    const engine = await leader();
    const fetch404 = holdRequestFetch(404);
    const outcome = engine.reconcileInner(["Request"]);
    await until("the fetch starts", fetch404.started);
    // Hold the apply queue, as slow persistence does, then queue an update
    // of r1 behind it.
    let unblock: () => void = () => {};
    void engine.chainApply(() => new Promise<void>((resolve) => (unblock = resolve)));
    void engine.enqueueApply(
      [
        {
          seq: engine.cursor.last_seq + 1,
          entity: "Request",
          row_id: "r1",
          kind: "update",
          data: { id: "r1", title: "Monitor arm" },
          timestamp: new Date().toISOString(),
        },
      ],
      undefined,
      { fromBroadcast: true },
    );
    fetch404.release();
    await new Promise((r) => setTimeout(r, 50));
    unblock();

    expect(await outcome).toMatchObject({ done: [], skipped: ["Request"] });
    await env!.flush();
    expect(env!.engine.store.get("Request", "r1")).toMatchObject({ title: "Monitor arm" });
  });

  test("a dropped entity keeps a row whose insert waited in the apply queue", async () => {
    const engine = await leader();
    const fetch404 = holdRequestFetch(404);
    const outcome = engine.reconcileInner(["Request"]);
    await until("the fetch starts", fetch404.started);
    let unblock: () => void = () => {};
    void engine.chainApply(() => new Promise<void>((resolve) => (unblock = resolve)));
    void engine.enqueueApply(
      [
        {
          seq: engine.cursor.last_seq + 1,
          entity: "Request",
          row_id: "r9",
          kind: "insert",
          data: { id: "r9", title: "Desk" },
          timestamp: new Date().toISOString(),
        },
      ],
      undefined,
      { fromBroadcast: true },
    );
    fetch404.release();
    await new Promise((r) => setTimeout(r, 50));
    unblock();

    expect(await outcome).toMatchObject({ done: [], skipped: ["Request"] });
    await env!.flush();
    expect(env!.engine.store.get("Request", "r1")).toBeNull();
    expect(env!.engine.store.get("Request", "r9")).not.toBeNull();
  });

  test("a failed fetch that spans a session change is reported as skipped", async () => {
    const engine = await leader();
    const fetch500 = holdRequestFetch(500);
    const outcome = engine.reconcileInner(["Request"]);
    await until("the fetch starts", fetch500.started);
    changeSession(engine);
    fetch500.release();

    expect(await outcome).toMatchObject({ done: [], skipped: ["Request"], failed: [] });
  });

  test("a fetch whose apply waits past a session change is reported as skipped", async () => {
    const engine = await leader();
    const enqueue = engine.enqueueReconcilePlan.bind(engine);
    engine.enqueueReconcilePlan = (...args: unknown[]) => {
      // The session changes while the plan waits in the apply queue.
      changeSession(engine);
      return enqueue(...args);
    };

    expect(await engine.reconcileInner(["Request"])).toMatchObject({ done: [], skipped: ["Request"], failed: [] });
    expect(env!.engine.store.get("Request", "r1")).not.toBeNull();
  });
});
