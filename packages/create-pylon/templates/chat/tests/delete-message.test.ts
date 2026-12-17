// deleteMessage is the only way to delete a message (the Message policy
// denies client deletes). The client waits for its result before it reports
// success, so it must refuse what it does not delete.
import { expect, test } from "bun:test";
import deleteMessage from "../functions/deleteMessage";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<unknown>;

function fakeCtx(userId: string | null, rows: Row[], deleteChangesRow = true) {
  const deleted: string[] = [];
  const get = async (_entity: string, id: string) => rows.find((r) => r.id === id) ?? null;
  const ctx = {
    auth: { userId },
    db: {
      get,
      unsafe: {
        async delete(_entity: string, id: string) {
          deleted.push(id);
          return deleteChangesRow;
        },
      },
    },
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  return { ctx, deleted };
}

const run = (ctx: unknown, args: Record<string, unknown>) =>
  (deleteMessage as unknown as { handler: Handler }).handler(ctx, args);

test("deletes the caller's own message", async () => {
  const { ctx, deleted } = fakeCtx("u1", [{ id: "m1", authorId: "u1" }]);
  expect(await run(ctx, { messageId: "m1" })).toEqual({ ok: true });
  expect(deleted).toEqual(["m1"]);
});

test("refuses another person's message", async () => {
  const { ctx, deleted } = fakeCtx("u2", [{ id: "m1", authorId: "u1" }]);
  await expect(run(ctx, { messageId: "m1" })).rejects.toMatchObject({ code: "FORBIDDEN" });
  expect(deleted).toEqual([]);
});

test("refuses a message that no longer exists", async () => {
  const { ctx } = fakeCtx("u1", []);
  await expect(run(ctx, { messageId: "m1" })).rejects.toMatchObject({ code: "NOT_FOUND" });
});

test("reports NOT_FOUND when a concurrent delete removed the message first", async () => {
  // The read still sees the row, but another request deleted it before this
  // delete ran, so the delete changes nothing.
  const { ctx } = fakeCtx("u1", [{ id: "m1", authorId: "u1" }], false);
  await expect(run(ctx, { messageId: "m1" })).rejects.toMatchObject({ code: "NOT_FOUND" });
});
