// deleteGeneration is the only way to delete a generation (the Generation
// policy denies client deletes). The studio waits for its result before it
// reports success, so it must refuse what it does not delete.
import { expect, test } from "bun:test";
import deleteGeneration from "../functions/deleteGeneration";

type Row = { id: string; userId: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<unknown>;

function fakeCtx(userId: string, rows: Row[], deleteChangesRow = true) {
  const deleted: string[] = [];
  const ctx = {
    auth: { userId },
    db: {
      unsafe: {
        get: async (_entity: string, id: string) => rows.find((r) => r.id === id) ?? null,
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
  (deleteGeneration as unknown as { handler: Handler }).handler(ctx, args);

test("deletes the caller's own generation", async () => {
  const { ctx, deleted } = fakeCtx("u1", [{ id: "g1", userId: "u1" }]);
  expect(await run(ctx, { id: "g1" })).toEqual({ ok: true });
  expect(deleted).toEqual(["g1"]);
});

test("refuses another person's generation", async () => {
  const { ctx, deleted } = fakeCtx("u2", [{ id: "g1", userId: "u1" }]);
  await expect(run(ctx, { id: "g1" })).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(deleted).toEqual([]);
});

test("reports NOT_FOUND when a concurrent delete removed the generation first", async () => {
  const { ctx } = fakeCtx("u1", [{ id: "g1", userId: "u1" }], false);
  await expect(run(ctx, { id: "g1" })).rejects.toMatchObject({ code: "NOT_FOUND" });
});
