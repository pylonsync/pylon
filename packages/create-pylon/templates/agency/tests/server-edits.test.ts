import { describe, expect, test } from "bun:test";
import setCapacity from "../functions/setCapacity";
import upsertClient from "../functions/upsertClient";
import upsertInvoice from "../functions/upsertInvoice";
import upsertProject from "../functions/upsertProject";

// Server functions, called with a fake ctx. The signed-in user is the owner.

type Row = Record<string, unknown> & { id: string };

function fakeCtx(seed: Record<string, Row[]>) {
  const tables: Record<string, Row[]> = { User: [{ id: "u1", email: "owner@studio.test" }], ...seed };
  let next = 0;
  const table = (name: string) => (tables[name] ??= []);
  const get = async (name: string, id: string) => table(name).find((row) => row.id === id) ?? null;
  const db = {
    get,
    advisoryLock: async () => {},
    unsafe: {
      get,
      list: async (name: string) => [...table(name)],
      update: async (name: string, id: string, patch: Record<string, unknown>) => {
        Object.assign(table(name).find((row) => row.id === id)!, patch);
      },
      insert: async (name: string, row: Record<string, unknown>) => {
        const id = `${name.toLowerCase()}${++next}`;
        table(name).push({ ...row, id });
        return id;
      },
      query: async (name: string, filter: Record<string, unknown>) =>
        table(name).filter((row) => Object.entries(filter).every(([k, v]) => k.startsWith("$") || row[k] === v)),
    },
    query: async (name: string, filter: Record<string, unknown>) =>
      table(name).filter((row) => Object.entries(filter).every(([k, v]) => k.startsWith("$") || row[k] === v)),
  };
  const ctx = {
    auth: { userId: "u1" },
    env: { PYLON_OWNER_EMAIL: "owner@studio.test" },
    db,
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  return { ctx: ctx as never, tables };
}

const invoice = (fields: Record<string, unknown> = {}): Row => ({
  id: "i1",
  number: "INV-001",
  clientId: "c1",
  clientName: "Acme",
  amountCents: 10_000,
  lineItems: JSON.stringify([{ description: "Design", quantity: 1, unitCents: 10_000 }]),
  status: "sent",
  ...fields,
});

describe("upsertInvoice", () => {
  test("an amount-only edit removes the stored lines, so the bill shows the new amount", async () => {
    const { ctx, tables } = fakeCtx({ Invoice: [invoice()] });
    await upsertInvoice.handler(ctx, { id: "i1", amountCents: 5_000 });
    expect(tables.Invoice[0]).toMatchObject({ amountCents: 5_000, lineItems: null });
  });

  test("a null field is no change", async () => {
    const { ctx, tables } = fakeCtx({ Invoice: [invoice()] });
    await upsertInvoice.handler(ctx, { id: "i1", status: null, lineItems: null, notes: "Net 30" } as never);
    expect(tables.Invoice[0]).toMatchObject({ status: "sent", amountCents: 10_000, notes: "Net 30" });
    expect(tables.Invoice[0]!.lineItems).toBe(invoice().lineItems);
  });
});

describe("a null field is no change", () => {
  test("setCapacity", async () => {
    const { ctx, tables } = fakeCtx({ Capacity: [{ id: "cap", label: "Q1", openSlots: 3 }] });
    await setCapacity.handler(ctx, { label: null, openSlots: null } as never);
    expect(tables.Capacity[0]).toMatchObject({ label: "Q1", openSlots: 3 });
  });

  test("upsertClient", async () => {
    const { ctx, tables } = fakeCtx({ Client: [{ id: "c1", name: "Ada", status: "active" }] });
    await upsertClient.handler(ctx, { id: "c1", status: null, phone: "555" } as never);
    expect(tables.Client[0]).toMatchObject({ status: "active", phone: "555" });
  });

  test("upsertProject", async () => {
    const { ctx, tables } = fakeCtx({
      Project: [{ id: "p1", title: "Site", slug: "site", selected: true, published: true, order: 4 }],
    });
    await upsertProject.handler(ctx, { id: "p1", selected: null, published: null, order: null, summary: "New" } as never);
    expect(tables.Project[0]).toMatchObject({ selected: true, published: true, order: 4, summary: "New" });
  });
});
