// A query without $limit stops at the server's default limit. These tests run
// the functions that change or delete rows against a fake with a small
// default limit, so a missing batch loop leaves rows behind.
import { expect, test } from "bun:test";
import clearDemo from "../functions/clearDemo";
import finishTurn from "../functions/finishTurn";
import releaseTurn from "../functions/releaseTurn";
import sweep from "../functions/sweep";
import { fakeCtx } from "./fake-ctx";

type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown> = {}) =>
  (def as { handler: Handler }).handler(ctx, args);

test("clearDemo removes every sample row past the default limit", async () => {
  const { ctx, table } = fakeCtx({}, { defaultLimit: 50, maxLimit: 30 });
  const db = (ctx as any).db;
  for (let c = 0; c < 260; c++) await db.insert("Contact", { demo: true, handle: `+1512555${String(c).padStart(4, "0")}` });
  const contactId = table("Contact")[0].id;
  for (let i = 0; i < 450; i++) await db.insert("Message", { contactId, demo: true, text: `m${i}` });
  const realId = await db.insert("Contact", { demo: false, handle: "+15125559999" });
  await db.insert("Message", { contactId: realId, demo: false, text: "real" });
  const result = await run(clearDemo, ctx);
  expect(result.removed).toBe(710);
  expect(table("Message").map((r) => r.text)).toEqual(["real"]);
  expect(table("Contact").map((r) => r.id)).toEqual([realId]);
});

test("sweep fails every stuck text in an abandoned turn", async () => {
  const { ctx, table, scheduled } = fakeCtx({}, { defaultLimit: 50, maxLimit: 30 });
  const db = (ctx as any).db;
  const conversationId = await db.insert("Conversation", {
    contactId: "contact_x",
    turnState: "running",
    turnId: "t1",
    turnStartedAt: new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString(),
  });
  for (let i = 0; i < 260; i++) {
    await db.insert("Message", { conversationId, turnId: "t1", status: "processing", direction: "in" });
  }
  await run(sweep, ctx);
  for (const job of scheduled) if (job.fn === "releaseTurn") await run(releaseTurn, ctx, job.args);
  expect(table("Message").filter((m) => m.status === "processing")).toHaveLength(0);
  expect(table("Conversation")[0].turnState).toBe("idle");
});

test("finishTurn settles every text in the turn when the server clamps $limit", async () => {
  const { ctx, table } = fakeCtx({}, { defaultLimit: 50, maxLimit: 30 });
  const db = (ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550120", status: "allowed", optedOut: false });
  const conversationId = await db.insert("Conversation", { contactId, handle: "+15125550120", turnState: "running", turnId: "t1" });
  for (let i = 0; i < 95; i++) {
    await db.insert("Message", { conversationId, contactId, turnId: "t1", direction: "in", status: "processing" });
  }
  await run(finishTurn, ctx, { conversationId, turnId: "t1", outcome: "failed", detail: "x" });
  expect(table("Message").filter((m) => m.status === "processing")).toHaveLength(0);
});
