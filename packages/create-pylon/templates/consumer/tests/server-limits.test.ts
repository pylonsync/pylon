// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. These tests run the post
// functions against a fake with a small cap.
import { expect, test } from "bun:test";
import deletePost from "../functions/deletePost";
import likePost from "../functions/likePost";
import savePost from "../functions/savePost";
import unlikePost from "../functions/unlikePost";
import unsavePost from "../functions/unsavePost";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

const MAX_LIMIT = 30;

function fakeCtx(userId = "u1") {
  const tables = new Map<string, Row[]>();
  const locks: string[] = [];
  let seq = 0;
  const table = (name: string) => {
    if (!tables.has(name)) tables.set(name, []);
    return tables.get(name)!;
  };
  const write = {
    async insert(entity: string, data: Record<string, unknown>) {
      const id = `${entity}_${++seq}`;
      table(entity).push({ ...data, id });
      return id;
    },
    async delete(entity: string, id: string) {
      const rows = table(entity);
      const i = rows.findIndex((r) => r.id === id);
      if (i === -1) return false;
      rows.splice(i, 1);
      return true;
    },
    async query(entity: string, filter: Record<string, unknown>) {
      const rows = table(entity).filter((r) =>
        Object.entries(filter).every(([key, want]) => key.startsWith("$") || r[key] === want),
      );
      const asked = typeof filter.$limit === "number" ? filter.$limit : MAX_LIMIT;
      return rows.slice(0, Math.min(asked, MAX_LIMIT));
    },
  };
  const db = {
    ...write,
    unsafe: write,
    async get(entity: string, id: string) {
      return table(entity).find((r) => r.id === id) ?? null;
    },
    async advisoryLock(key: string) {
      locks.push(key);
    },
  };
  const ctx = {
    auth: { userId },
    db,
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  return { ctx, db, table, locks };
}

test("deletePost deletes every comment, like and save when the server caps the page", async () => {
  const { ctx, db, table, locks } = fakeCtx();
  const postId = await db.insert("Post", { authorId: "u1" });
  for (let i = 0; i < 95; i++) await db.insert("Comment", { postId, authorId: "u2" });
  for (let i = 0; i < 64; i++) await db.insert("Like", { postId, userId: `u${i}` });
  for (let i = 0; i < 31; i++) await db.insert("Save", { postId, userId: `u${i}` });
  await run(deletePost, ctx, { postId });
  expect(table("Comment")).toHaveLength(0);
  expect(table("Like")).toHaveLength(0);
  expect(table("Save")).toHaveLength(0);
  expect(table("Post")).toHaveLength(0);
  expect(locks).toEqual([`post:${postId}`]);
});

for (const [name, fn, entity] of [
  ["likePost", likePost, "Like"],
  ["savePost", savePost, "Save"],
] as const) {
  test(`${name} takes the post lock and refuses a deleted post`, async () => {
    const { ctx, table, locks } = fakeCtx();
    await expect(run(fn, ctx, { postId: "gone", userId: "u1" })).rejects.toThrow("That post was deleted.");
    expect(locks).toEqual(["post:gone"]);
    expect(table(entity)).toHaveLength(0);
  });

  test(`${name} writes one row per person per post`, async () => {
    const { ctx, db, table } = fakeCtx();
    const postId = await db.insert("Post", { authorId: "u2" });
    const first = await run(fn, ctx, { postId, userId: "u1" });
    const second = await run(fn, ctx, { postId, userId: "u1" });
    expect(second.id).toBe(first.id);
    expect(table(entity)).toEqual([expect.objectContaining({ postId, userId: "u1" })]);
  });
}

// A tap queued on the device can reach the server after another user signed
// in. The call names the user who tapped, and the server refuses it for
// another user.
for (const [name, fn, entity] of [
  ["likePost", likePost, "Like"],
  ["savePost", savePost, "Save"],
  ["unlikePost", unlikePost, "Like"],
  ["unsavePost", unsavePost, "Save"],
] as const) {
  test(`${name} refuses a call made for another user`, async () => {
    const { ctx, db, table, locks } = fakeCtx("u2");
    const postId = await db.insert("Post", { authorId: "u3" });
    const theirs = await db.insert(entity, { postId, userId: "u2" });
    await expect(run(fn, ctx, { postId, userId: "u1" })).rejects.toMatchObject({ code: "USER_CHANGED" });
    expect(table(entity)).toEqual([expect.objectContaining({ id: theirs, userId: "u2" })]);
    expect(locks).toEqual([]);
  });
}

for (const [name, fn, entity] of [
  ["unlikePost", unlikePost, "Like"],
  ["unsavePost", unsavePost, "Save"],
] as const) {
  test(`${name} removes only the caller's row, under the post lock`, async () => {
    const { ctx, db, table, locks } = fakeCtx();
    const postId = await db.insert("Post", { authorId: "u2" });
    const mine = await db.insert(entity, { postId, userId: "u1" });
    await db.insert(entity, { postId, userId: "u2" });
    // The answer names the deleted row: the client waits for it to go.
    expect(await run(fn, ctx, { postId, userId: "u1" })).toEqual({ deleted: [mine] });
    expect(table(entity)).toEqual([expect.objectContaining({ postId, userId: "u2" })]);
    expect(locks).toEqual([`post:${postId}`]);
    // A second call finds nothing and changes nothing.
    expect(await run(fn, ctx, { postId, userId: "u1" })).toEqual({ deleted: [] });
    expect(table(entity)).toHaveLength(1);
  });
}
