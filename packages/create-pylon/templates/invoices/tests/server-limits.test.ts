// The server clamps $limit to PYLON_QUERY_MAX_LIMIT, so a read can return
// fewer rows than asked for while more rows match. These tests run the
// functions that read or delete many rows against a fake with a small cap.
import { expect, test } from "bun:test";
import createInvoice from "../functions/createInvoice";
import deleteDraft from "../functions/deleteDraft";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;
const run = (def: unknown, ctx: unknown, args: Record<string, unknown>) =>
  (def as { handler: Handler }).handler(ctx, args);

const MAX_LIMIT = 30;

function matches(row: Row, filter: Record<string, unknown>): boolean {
  return Object.entries(filter).every(([key, want]) => {
    if (key.startsWith("$")) return true;
    if (want && typeof want === "object" && "$like" in want) {
      return String(row[key] ?? "").includes(String((want as { $like: string }).$like));
    }
    return row[key] === want;
  });
}

function fakeCtx() {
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
  };
  const db = {
    ...write,
    unsafe: write,
    async get(entity: string, id: string) {
      return table(entity).find((r) => r.id === id) ?? null;
    },
    async query(entity: string, filter: Record<string, unknown>) {
      let rows = table(entity).filter((r) => matches(r, filter));
      const order = filter.$order as Record<string, "asc" | "desc"> | undefined;
      if (order) {
        const [field, dir] = Object.entries(order)[0];
        rows = [...rows].sort((a, b) => String(a[field]).localeCompare(String(b[field])));
        if (dir === "desc") rows.reverse();
      }
      const offset = typeof filter.$offset === "number" ? filter.$offset : 0;
      const asked = typeof filter.$limit === "number" ? filter.$limit : MAX_LIMIT;
      return rows.slice(offset, offset + Math.min(asked, MAX_LIMIT));
    },
    async advisoryLock(key: string) {
      locks.push(key);
    },
  };
  const ctx = {
    auth: { userId: "u1" },
    db,
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  return { ctx, db, table, locks };
}

test("createInvoice reads every number of the year when the server caps the page", async () => {
  const { ctx, db } = fakeCtx();
  const year = new Date().getUTCFullYear();
  for (let i = 1; i <= 101; i++) {
    await db.insert("Invoice", { number: `INV-${year}-${String(i).padStart(4, "0")}` });
  }
  const result = await run(createInvoice, ctx, {});
  expect(result.number).toBe(`INV-${year}-0102`);
});

test("deleteDraft deletes every line when the server caps the page", async () => {
  const { ctx, db, table, locks } = fakeCtx();
  const invoiceId = await db.insert("Invoice", { number: "INV-2026-0001", status: "draft" });
  for (let i = 0; i < 95; i++) await db.insert("LineItem", { invoiceId });
  const result = await run(deleteDraft, ctx, { invoiceId });
  expect(result.lines).toBe(95);
  expect(table("LineItem")).toHaveLength(0);
  expect(table("Invoice")).toHaveLength(0);
  // createInvoice pages under this lock, so a delete cannot shift its pages.
  expect(locks[0]).toBe("invoice-number");
});
