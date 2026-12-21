import { describe, expect, test } from "bun:test";
import type { InvoiceRow } from "../lib/agency";
import {
  initialItems,
  invoiceFieldsFrom,
  invoiceTotals,
  itemsToSave,
  lineItemsProblem,
  nextInvoiceNumber,
  readDecimal,
  readWholeNumber,
} from "../lib/studio";

const invoice = (over: Partial<InvoiceRow>): InvoiceRow => ({
  id: "i",
  number: "INV-001",
  clientId: "c",
  clientName: "Ada",
  amountCents: 1000,
  status: "draft",
  createdAt: "2026-01-01",
  ...over,
});

describe("invoices", () => {
  test("paid and outstanding totals skip drafts", () => {
    const totals = invoiceTotals([
      invoice({ status: "paid", amountCents: 500 }),
      invoice({ status: "sent", amountCents: 200 }),
      invoice({ status: "overdue", amountCents: 100 }),
      invoice({ status: "draft", amountCents: 9999 }),
    ]);
    expect(totals).toEqual({ paid: 500, outstanding: 300 });
  });

  test("the next number follows the highest INV number", () => {
    expect(nextInvoiceNumber([])).toBe("INV-001");
    expect(nextInvoiceNumber([{ number: "INV-004" }, { number: "INV-002" }])).toBe("INV-005");
    expect(nextInvoiceNumber([{ number: "A-1" }, { number: "B-2" }])).toBe("INV-003");
  });

  test("an invoice with no lines edits as one line at its total", () => {
    expect(initialItems(invoice({ amountCents: 125050 }))).toEqual([
      { description: "Services", quantity: "1", unit: "1250.50" },
    ]);
    expect(initialItems(null)).toEqual([{ description: "", quantity: "1", unit: "" }]);
  });

  test("blank lines are dropped and dollars become cents", () => {
    expect(
      itemsToSave([
        { description: " Design ", quantity: "2", unit: "100.5" },
        { description: "", quantity: "1", unit: "" },
      ]),
    ).toEqual([{ description: "Design", quantity: 2, unitCents: 10050 }]);
  });
});

describe("invoice form", () => {
  test("a new invoice starts as a draft for the first client", () => {
    const fields = invoiceFieldsFrom(null, [{ id: "c1", name: "Ada" } as never], "INV-007");
    expect(fields).toMatchObject({ number: "INV-007", clientId: "c1", status: "draft" });
  });

  test("an unknown status edits as a draft", () => {
    expect(invoiceFieldsFrom(invoice({ status: "void" }), [], "INV-002").status).toBe("draft");
  });
});

describe("number input", () => {
  test("a decimal must be the whole input", () => {
    expect(readDecimal("1,240.5")).toBe(1240.5);
    expect(readDecimal(" 12 ")).toBe(12);
    expect(readDecimal(".5")).toBe(0.5);
    for (const bad of ["1,5", "8%5", "%", "1.2.3", "-1", "", "12abc"]) expect(readDecimal(bad)).toBeNull();
  });

  test("a whole number has digits only", () => {
    expect(readWholeNumber("3")).toBe(3);
    for (const bad of ["2.5", "-1", "1,5", "", "3 slots"]) expect(readWholeNumber(bad)).toBeNull();
  });

  test("a line with a bad quantity or price is refused, and blank lines are skipped", () => {
    expect(lineItemsProblem([{ description: "", quantity: "1", unit: "" }])).toBeNull();
    expect(lineItemsProblem([{ description: "Design", quantity: "1,5", unit: "100" }])).toBe(
      "Enter a number for the quantity on line 1.",
    );
    expect(
      lineItemsProblem([
        { description: "Design", quantity: "1", unit: "100" },
        { description: "Build", quantity: "2", unit: "8%5" },
      ]),
    ).toBe("Enter a number for the price on line 2.");
    expect(lineItemsProblem([{ description: "Design", quantity: "2", unit: "$1,500.50" }])).toBeNull();
    expect(itemsToSave([{ description: "Design", quantity: "2", unit: "$1,500.50" }])).toEqual([
      { description: "Design", quantity: 2, unitCents: 150050 },
    ]);
  });
});
