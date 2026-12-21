// releaseTurn, beginTurn and finishTurn all change a conversation's turn.
// They take the contact's lock and read the conversation again under it, and
// a release fails only the texts of the turn it abandons. The sweep takes no
// contact lock: it schedules one releaseTurn per stale turn.
import { expect, test } from "bun:test";
import beginTurn from "../functions/beginTurn";
import finishTurn from "../functions/finishTurn";
import releaseTurn from "../functions/releaseTurn";
import sweep from "../functions/sweep";
import { fakeCtx } from "./fake-ctx";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (def as { handler: Handler }).handler(ctx, args);

/** Run the sweep, then the releaseTurn jobs it scheduled. */
async function sweepAndRelease(ctx: unknown, scheduled: { fn: string; args: Record<string, unknown> }[]) {
  const before = scheduled.length;
  await run(sweep, ctx);
  for (const job of scheduled.slice(before)) {
    if (job.fn === "releaseTurn") await run(releaseTurn, ctx, job.args);
  }
}

const longAgo = () => new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString();

test("the sweep takes no contact lock and schedules one release per stale turn", async () => {
  const { ctx, log, scheduled } = fakeCtx();
  const db = (ctx as any).db;
  const ids: string[] = [];
  for (const handle of ["+15125550140", "+15125550141"]) {
    const contactId = await db.insert("Contact", { handle, status: "allowed" });
    ids.push(
      await db.insert("Conversation", { contactId, turnState: "running", turnId: `t-${handle}`, turnStartedAt: longAgo() }),
    );
  }
  const freshContact = await db.insert("Contact", { handle: "+15125550142", status: "allowed" });
  await db.insert("Conversation", {
    contactId: freshContact,
    turnState: "running",
    turnId: "fresh",
    turnStartedAt: new Date().toISOString(),
  });
  const result = await run(sweep, ctx);
  // A sweep that held several contact locks could deadlock with a relayApply
  // batch that takes the same locks in another order.
  expect(log.filter((l: string) => l.startsWith("lock "))).toEqual([]);
  expect(scheduled.filter((j) => j.fn === "releaseTurn").map((j) => j.args)).toEqual([
    { conversationId: ids[0], turnId: "t-+15125550140" },
    { conversationId: ids[1], turnId: "t-+15125550141" },
  ]);
  expect(result.releasing).toBe(2);
});

test("the sweep fails only the abandoned turn's texts", async () => {
  const { ctx, table, scheduled } = fakeCtx({}, { maxLimit: 30 });
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550130", status: "allowed" });
  const conversationId = await db.insert("Conversation", {
    contactId,
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  for (let i = 0; i < 40; i++) {
    await db.insert("Message", { conversationId, contactId, turnId: "t1", status: "processing", direction: "in" });
  }
  // A text of a newer turn that is in "processing" at the same time.
  const newer = await db.insert("Message", { conversationId, contactId, turnId: "t2", status: "processing", direction: "in" });
  await sweepAndRelease(ctx, scheduled);
  const byId = new Map(table("Message").map((m) => [m.id, m]));
  expect(byId.get(newer)?.status).toBe("processing");
  expect(table("Message").filter((m) => m.turnId === "t1" && m.status !== "failed")).toHaveLength(0);
});

test("releaseTurn takes the contact's lock, then reads the conversation again", async () => {
  const { ctx, log, scheduled } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550131", status: "allowed" });
  const conversationId = await db.insert("Conversation", {
    contactId,
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  await sweepAndRelease(ctx, scheduled);
  const lock = log.indexOf(`lock contact:${contactId}`);
  expect(lock).toBeGreaterThanOrEqual(0);
  expect(log.indexOf(`get Conversation ${conversationId}`, lock)).toBeGreaterThan(lock);
});

test("releaseTurn leaves a turn that a newer claim replaced before it got the lock", async () => {
  const { ctx, table, scheduled } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550132", status: "allowed" });
  const conversationId = await db.insert("Conversation", {
    contactId,
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  const old = await db.insert("Message", { conversationId, contactId, turnId: "t1", status: "processing", direction: "in" });
  // beginTurn claims a new turn while the sweep waits for the lock.
  const lock = db.advisoryLock;
  db.advisoryLock = async (key: string) => {
    await lock(key);
    const conversation = table("Conversation").find((c) => c.id === conversationId)!;
    Object.assign(conversation, { turnId: "t2", turnStartedAt: new Date().toISOString() });
  };
  await sweepAndRelease(ctx, scheduled);
  expect(table("Conversation")[0]).toMatchObject({ turnState: "running", turnId: "t2" });
  expect(table("Message").find((m) => m.id === old)?.status).toBe("processing");
});

test("beginTurn takes the contact's lock, then reads the conversation again", async () => {
  const { ctx, log } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550133", status: "allowed" });
  const conversationId = await db.insert("Conversation", { contactId, handle: "+15125550133", turnState: "idle" });
  await run(beginTurn, ctx, { conversationId });
  const lock = log.indexOf(`lock contact:${contactId}`);
  expect(lock).toBeGreaterThan(0);
  expect(log.indexOf(`get Conversation ${conversationId}`, lock)).toBeGreaterThan(lock);
});

test("beginTurn fails the texts of a stale turn it takes over", async () => {
  const { ctx, table } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550134", status: "allowed" });
  const conversationId = await db.insert("Conversation", {
    contactId,
    handle: "+15125550134",
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  const stuck = await db.insert("Message", { conversationId, contactId, turnId: "t1", status: "processing", direction: "in", text: "old" });
  const waiting = await db.insert("Message", {
    conversationId,
    contactId,
    status: "received",
    direction: "in",
    text: "new",
    createdAt: new Date().toISOString(),
  });
  const result = await run(beginTurn, ctx, { conversationId });
  expect(result.state).toBe("started");
  const byId = new Map(table("Message").map((m) => [m.id, m]));
  expect(byId.get(stuck)?.status).toBe("failed");
  expect(byId.get(waiting)).toMatchObject({ status: "processing", turnId: result.turnId });
});

test("a late finishTurn of a turn beginTurn took over with nothing waiting queues no reply", async () => {
  const { ctx, table } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550135", status: "allowed", optedOut: false });
  const conversationId = await db.insert("Conversation", {
    contactId,
    handle: "+15125550135",
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  const stuck = await db.insert("Message", { conversationId, contactId, turnId: "t1", status: "processing", direction: "in", text: "old" });
  const result = await run(beginTurn, ctx, { conversationId });
  expect(result.state).toBe("idle");
  expect(table("Conversation")[0]).toMatchObject({ turnState: "idle", turnId: null, turnStartedAt: null });
  expect(table("Message").find((m) => m.id === stuck)?.status).toBe("failed");
  // The abandoned worker finishes after all.
  const late = await run(finishTurn, ctx, { conversationId, turnId: "t1", outcome: "answered", chunks: ["Late reply"] });
  expect(late.ok).toBe(false);
  expect(table("Message").filter((m) => m.direction === "out")).toHaveLength(0);
});
