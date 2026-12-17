// The sweep, beginTurn and finishTurn all change a conversation's turn. They
// take the contact's lock and read the conversation again under it, and the
// sweep fails only the texts of the turn it abandons.
import { expect, test } from "bun:test";
import beginTurn from "../functions/beginTurn";
import sweep from "../functions/sweep";
import { fakeCtx } from "./fake-ctx";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (def as { handler: Handler }).handler(ctx, args);

const longAgo = () => new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString();

test("the sweep fails only the abandoned turn's texts", async () => {
  const { ctx, table } = fakeCtx({}, { maxLimit: 30 });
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
  await run(sweep, ctx);
  const byId = new Map(table("Message").map((m) => [m.id, m]));
  expect(byId.get(newer)?.status).toBe("processing");
  expect(table("Message").filter((m) => m.turnId === "t1" && m.status !== "failed")).toHaveLength(0);
});

test("the sweep takes the contact's lock, then reads the conversation again", async () => {
  const { ctx, log } = fakeCtx();
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550131", status: "allowed" });
  const conversationId = await db.insert("Conversation", {
    contactId,
    turnState: "running",
    turnId: "t1",
    turnStartedAt: longAgo(),
  });
  await run(sweep, ctx);
  const lock = log.indexOf(`lock contact:${contactId}`);
  expect(lock).toBeGreaterThanOrEqual(0);
  expect(log.indexOf(`get Conversation ${conversationId}`, lock)).toBeGreaterThan(lock);
});

test("the sweep leaves a turn that a newer claim replaced before it got the lock", async () => {
  const { ctx, table } = fakeCtx();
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
  await run(sweep, ctx);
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
