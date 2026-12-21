import { describe, expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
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
});

// A missing field means "no change". The edit functions do not accept null,
// so a null never reaches a handler as a value its type says is impossible.
describe("a null field is rejected before the handler runs", () => {
  const cases = [
    ["setCapacity", setCapacity, { label: null }, "label"],
    ["setCapacity", setCapacity, { openSlots: null }, "openSlots"],
    ["upsertClient", upsertClient, { id: "c1", status: null }, "status"],
    ["upsertProject", upsertProject, { id: "p1", order: null }, "order"],
    ["upsertProject", upsertProject, { id: "p1", published: null }, "published"],
    ["upsertInvoice", upsertInvoice, { id: "i1", lineItems: null }, "lineItems"],
    ["upsertInvoice", upsertInvoice, { id: "i1", status: null }, "status"],
  ] as const;

  for (const [name, fn, sent, field] of cases) {
    test(`${name} ${field}`, () => {
      const result = validateArgs(sent, fn.args!);
      expect(result.valid).toBe(false);
      expect(result.errors[0]).toStartWith(`${field}: expected `);
      expect(result.errors[0]).toContain("got null");
    });
  }

  test("the same edits with the field left out are valid", () => {
    expect(validateArgs({ id: "c1" }, upsertClient.args!).valid).toBe(true);
    expect(validateArgs({ id: "i1", notes: "Net 30" }, upsertInvoice.args!).valid).toBe(true);
    expect(validateArgs({}, setCapacity.args!).valid).toBe(true);
  });
});
