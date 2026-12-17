import { expect, test } from "bun:test";
import duplicateNote from "../functions/duplicateNote";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

class FnError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

// A fake ctx with no policy engine: `ctx.db.get` returns any row. The
// function must refuse another user's note by itself.
function fakeCtx(userId: string | null, rows: Row[], strict = false) {
  const notes = [...rows];
  let seq = 0;
  return {
    notes,
    ctx: {
      auth: { userId, isAdmin: false, tenantId: null },
      error: (code: string, message: string) => new FnError(code, message),
      db: {
        async get(entity: string, id: string) {
          expect(entity).toBe("Note");
          const row = notes.find((r) => r.id === id) ?? null;
          // Strict policies refuse the read of a row the caller may not see.
          if (strict && row && row.userId !== userId) throw new FnError("POLICY_DENIED", "denied by policy note_access");
          return row;
        },
        async insert(entity: string, data: Record<string, unknown>) {
          expect(entity).toBe("Note");
          const id = `copy_${++seq}`;
          notes.push({ ...data, id });
          return id;
        },
        unsafe: {
          get: () => {
            throw new Error("duplicateNote must read with the caller's access");
          },
          insert: () => {
            throw new Error("duplicateNote must write with the caller's access");
          },
        },
      },
    },
  };
}

const mine: Row = { id: "n1", userId: "u1", title: "Plan", body: "Text", pinned: true };
const theirs: Row = { id: "n2", userId: "u2", title: "Secret", body: "Not yours", pinned: false };

test("copies the caller's note, unpinned, titled as a copy", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine, theirs]);
  const result = await run(duplicateNote, ctx, { id: "n1" });
  const copy = notes.find((r) => r.id === result.id);
  expect(copy).toMatchObject({ userId: "u1", title: "Plan copy", body: "Text", pinned: false });
  expect(typeof copy?.updatedAt).toBe("string");
});

test("refuses another user's note", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine, theirs]);
  await expect(run(duplicateNote, ctx, { id: "n2" })).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(notes).toHaveLength(2);
});

test("with strict policies, another user's note gets the same NOT_FOUND as a missing one", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine, theirs], true);
  await expect(run(duplicateNote, ctx, { id: "n2" })).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(notes).toHaveLength(2);
});

test("refuses a missing note with the same error", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine]);
  await expect(run(duplicateNote, ctx, { id: "nope" })).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(notes).toHaveLength(1);
});

test("refuses a caller with no session", async () => {
  const { ctx } = fakeCtx(null, [mine]);
  await expect(run(duplicateNote, ctx, { id: "n1" })).rejects.toMatchObject({ code: "UNAUTHENTICATED" });
});

test("names a copy of an untitled note", async () => {
  const { ctx, notes } = fakeCtx("u1", [{ ...mine, title: "" }]);
  const result = await run(duplicateNote, ctx, { id: "n1" });
  expect(notes.find((r) => r.id === result.id)?.title).toBe("Untitled copy");
});

test("the copy gets the text the editor sends, not the stored text", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine]);
  const result = await run(duplicateNote, ctx, { id: "n1", title: "Plan v2", body: "Unsaved text" });
  const copy = notes.find((n) => n.id === result.id)!;
  expect(copy.title).toBe("Plan v2 copy");
  expect(copy.body).toBe("Unsaved text");
});

test("the text in the request does not open another user's note", async () => {
  const { ctx, notes } = fakeCtx("u1", [mine, theirs]);
  await expect(run(duplicateNote, ctx, { id: "n2", title: "x", body: "y" })).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(notes).toHaveLength(2);
});
