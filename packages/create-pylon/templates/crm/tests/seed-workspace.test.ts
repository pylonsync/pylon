import { expect, test } from "bun:test";
import seedWorkspace from "../functions/seedWorkspace";

type Handler = (
  ctx: unknown,
  args: Record<string, unknown>,
) => Promise<{ seeded: boolean; holds: { companies: number; contacts: number; deals: number } }>;
const run = (ctx: unknown) => (seedWorkspace as unknown as { handler: Handler }).handler(ctx, {});

// A fake ctx with existing rows. The seed must return before it writes.
// `ctx.db.query` returns the rows `callerSees` keeps, as under strict
// function policies; `ctx.db.unsafe.query` returns every row.
function fakeCtx(rows: Record<string, unknown[]>, callerSees: (row: unknown) => boolean = () => true) {
  const inserts: string[] = [];
  const pick = (entity: string, filter: { $limit?: number }, keep: (row: unknown) => boolean) =>
    (rows[entity] ?? []).filter(keep).slice(0, filter.$limit ?? Infinity);
  return {
    inserts,
    ctx: {
      auth: { userId: "u1", isAdmin: false, tenantId: null },
      db: {
        query: async (entity: string, filter: { $limit?: number }) => pick(entity, filter, callerSees),
        advisoryLock: async () => {},
        insert: async (entity: string) => {
          inserts.push(entity);
          return `${entity}_${inserts.length}`;
        },
        unsafe: {
          query: async (entity: string, filter: { $limit?: number }) => pick(entity, filter, () => true),
          insert: async (entity: string) => {
            inserts.push(entity);
            return `${entity}_${inserts.length}`;
          },
        },
      },
    },
  };
}

test.each(["Company", "Contact", "Deal"])("a workspace with a %s is not seeded", async (entity) => {
  const { ctx, inserts } = fakeCtx({ [entity]: [{ id: "x1" }] });
  expect(await run(ctx)).toEqual({
    seeded: false,
    holds: {
      companies: entity === "Company" ? 1 : 0,
      contacts: entity === "Contact" ? 1 : 0,
      deals: entity === "Deal" ? 1 : 0,
    },
  });
  expect(inserts).toEqual([]);
});

test("an empty workspace is seeded", async () => {
  const { ctx, inserts } = fakeCtx({});
  expect((await run(ctx)).seeded).toBe(true);
  expect(inserts).toContain("Deal");
});

test("a workspace whose rows the caller cannot read is not seeded again", async () => {
  const { ctx, inserts } = fakeCtx(
    { Deal: [{ id: "d1", ownerId: "u2" }] },
    (row) => (row as { ownerId?: string }).ownerId === "u1",
  );
  expect(await run(ctx)).toEqual({ seeded: false, holds: { companies: 0, contacts: 0, deals: 0 } });
  expect(inserts).toEqual([]);
});
