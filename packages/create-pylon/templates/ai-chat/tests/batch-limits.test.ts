// A query without $limit stops at the server's default limit. These tests run
// the functions that change or delete many rows against a fake whose default
// limit is small, so a missing batch loop leaves rows behind. The fake also
// logs each advisory lock and each get, to check that a mutation locks a
// conversation before it reads it.
import { expect, test } from "bun:test";
import claimGuestHistory from "../functions/claimGuestHistory";
import deleteConversation from "../functions/deleteConversation";
import prepareGuestClaim from "../functions/prepareGuestClaim";
import beginTurn from "../functions/_beginTurn";
import finishTurn from "../functions/_finishTurn";
import renameConversation from "../functions/renameConversation";
import stopResponse from "../functions/stopResponse";
import { hashClaimCode, newClaimCode } from "../lib/claim";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

const DEFAULT_LIMIT = 50;
// The server's PYLON_QUERY_MAX_LIMIT in these tests, below every BATCH.
const MAX_LIMIT = 30;

function fakeCtx(userId: string) {
  const tables = new Map<string, Row[]>();
  let seq = 0;
  const log: string[] = [];
  const table = (name: string) => {
    if (!tables.has(name)) tables.set(name, []);
    return tables.get(name)!;
  };
  const unsafe = {
    async get(entity: string, id: string) {
      log.push(`get ${entity} ${id}`);
      return table(entity).find((r) => r.id === id) ?? null;
    },
    async query(entity: string, filter: Record<string, unknown>) {
      const rows = table(entity).filter((r) =>
        Object.entries(filter).every(([k, v]) => k.startsWith("$") || r[k] === v),
      );
      // Like the server: a $limit above PYLON_QUERY_MAX_LIMIT is clamped to it.
      return rows.slice(0, typeof filter.$limit === "number" ? Math.min(filter.$limit, MAX_LIMIT) : DEFAULT_LIMIT);
    },
    async insert(entity: string, data: Record<string, unknown>) {
      const id = `${entity}_${++seq}`;
      table(entity).push({ ...data, id });
      return id;
    },
    async update(entity: string, id: string, patch: Record<string, unknown>) {
      Object.assign(table(entity).find((r) => r.id === id) ?? {}, patch);
    },
    async delete(entity: string, id: string) {
      const rows = table(entity);
      const i = rows.findIndex((r) => r.id === id);
      if (i !== -1) rows.splice(i, 1);
    },
  };
  const ctx = {
    auth: { userId, isGuest: userId.startsWith("guest_") },
    db: {
      unsafe,
      async advisoryLock(key: string) {
        log.push(`lock ${key}`);
      },
    },
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  return { ctx, unsafe, table, log };
}

test("deleteConversation deletes every message past the default limit", async () => {
  const { ctx, unsafe, table } = fakeCtx("guest_a");
  const conversationId = await unsafe.insert("Conversation", { userId: "guest_a", title: "Long" });
  for (let i = 0; i < 230; i++) await unsafe.insert("Message", { conversationId, userId: "guest_a" });
  const result = await run(deleteConversation, ctx, { conversationId });
  expect(result.deleted).toBe(230);
  expect(table("Message")).toHaveLength(0);
  expect(table("Conversation")).toHaveLength(0);
});

test("claimGuestHistory moves every conversation and message past the default limit", async () => {
  const { ctx, unsafe, table } = fakeCtx("user_1");
  const code = newClaimCode();
  await unsafe.insert("GuestClaim", {
    guestId: "guest_b",
    codeHash: await hashClaimCode(code),
    expiresAt: new Date(Date.now() + 60_000).toISOString(),
  });
  for (let i = 0; i < 120; i++) {
    const conversationId = await unsafe.insert("Conversation", { userId: "guest_b" });
    await unsafe.insert("Message", { conversationId, userId: "guest_b" });
    await unsafe.insert("Message", { conversationId, userId: "guest_b" });
  }
  // One conversation with more messages than a batch.
  const long = await unsafe.insert("Conversation", { userId: "guest_b" });
  for (let i = 0; i < 230; i++) await unsafe.insert("Message", { conversationId: long, userId: "guest_b" });
  const result = await run(claimGuestHistory, ctx, { code });
  expect(result.moved).toBe(121);
  expect(table("Conversation").every((c) => c.userId === "user_1")).toBe(true);
  expect(table("Message").every((m) => m.userId === "user_1")).toBe(true);
});

// The lock comes before the first read of the conversation or message.
function lockedBeforeRead(log: string[], conversationId: string, read: string) {
  const lock = log.indexOf(`lock conversation:${conversationId}`);
  expect(lock).toBeGreaterThanOrEqual(0);
  expect(log.indexOf(read, lock)).toBeGreaterThan(lock);
}

test("deleteConversation and renameConversation lock the conversation before they read it", async () => {
  for (const [def, args] of [
    [deleteConversation, {}],
    [renameConversation, { title: "New" }],
  ] as const) {
    const { ctx, unsafe, log } = fakeCtx("guest_c");
    const conversationId = await unsafe.insert("Conversation", { userId: "guest_c" });
    await run(def, ctx, { conversationId, ...args });
    lockedBeforeRead(log, conversationId, `get Conversation ${conversationId}`);
  }
});

test("stopResponse takes the conversation lock", async () => {
  const { ctx, unsafe, log } = fakeCtx("guest_d");
  const conversationId = await unsafe.insert("Conversation", { userId: "guest_d" });
  await run(stopResponse, ctx, { conversationId, content: "" });
  expect(log[0]).toBe(`lock conversation:${conversationId}`);
});

test("_finishTurn reads the message again under the conversation lock", async () => {
  const { ctx, unsafe, log } = fakeCtx("guest_e");
  const conversationId = await unsafe.insert("Conversation", { userId: "guest_e" });
  const messageId = await unsafe.insert("Message", {
    conversationId,
    userId: "guest_e",
    status: "streaming",
    content: "",
  });
  await unsafe.insert("ReplyLog", { userId: "guest_e", messageId });
  await run(finishTurn, ctx, { messageId, content: "Hi", status: "done" });
  lockedBeforeRead(log, conversationId, `get Message ${messageId}`);
});

test("claimGuestHistory locks each conversation before it moves it", async () => {
  const { ctx, unsafe, log } = fakeCtx("user_2");
  const code = newClaimCode();
  await unsafe.insert("GuestClaim", {
    guestId: "guest_f",
    codeHash: await hashClaimCode(code),
    expiresAt: new Date(Date.now() + 60_000).toISOString(),
  });
  const conversationId = await unsafe.insert("Conversation", { userId: "guest_f" });
  await run(claimGuestHistory, ctx, { code });
  lockedBeforeRead(log, conversationId, `get Conversation ${conversationId}`);
});

test("_beginTurn locks the conversation before it checks the owner", async () => {
  const { ctx, unsafe, log } = fakeCtx("guest_g");
  const conversationId = await unsafe.insert("Conversation", { userId: "someone_else" });
  await expect(run(beginTurn, ctx, { conversationId, content: "Hi", model: "m" })).rejects.toThrow();
  lockedBeforeRead(log, conversationId, `get Conversation ${conversationId}`);
});

test("prepareGuestClaim replaces every earlier claim of the guest", async () => {
  const { ctx, unsafe, table } = fakeCtx("guest_h");
  const future = new Date(Date.now() + 60_000).toISOString();
  for (let i = 0; i < 120; i++) await unsafe.insert("GuestClaim", { guestId: "guest_h", codeHash: `h${i}`, expiresAt: future });
  const result = await run(prepareGuestClaim, ctx, {});
  expect(result.code).toBeString();
  expect(table("GuestClaim")).toHaveLength(1);
});
