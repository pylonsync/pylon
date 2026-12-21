// The owner dashboard reads its lists a page at a time and its numbers with
// counts and the kept sales totals. These tests run the functions against a
// fake database that, like a server with a small PYLON_QUERY_MAX_LIMIT,
// returns at most a few rows from any query. A list that stops on a short
// page, or a total that misses a status change, comes out wrong here.
import { describe, expect, test } from "bun:test";
import ordersForOwner from "../functions/ordersForOwner";
import orderSummaryForOwner from "../functions/orderSummaryForOwner";
import reserveCart from "../functions/reserveCart";
import markGroupPaid from "../functions/markGroupPaid";
import releaseGroup from "../functions/releaseGroup";
import cancelOrder from "../functions/cancelOrder";
import fulfillOrder from "../functions/fulfillOrder";
import type { PageCursor } from "../lib/key-page";
import { readSalesTotal } from "../lib/sales-total";
import { fakeCtx, fakeDb, run } from "./fake-db";

const OWNER = "owner@example.com";

async function setup(maxLimit: number) {
  const { db, table } = fakeDb(maxLimit);
  const userId = await db.insert("User", { email: OWNER });
  const ctx = fakeCtx(db, userId, { PYLON_OWNER_EMAIL: OWNER });
  await db.insert("Product", { slug: "fig", name: "Fig", priceCents: 2000, stock: 1000 });
  await db.insert("Product", { slug: "oak", name: "Oak", priceCents: 3500, stock: 1000 });
  return { db, table, ctx };
}

function addOrder(db: ReturnType<typeof fakeDb>["db"], status: string, createdAt: string, qty = 1) {
  return db.insert("Order", {
    orderGroupId: `g-${createdAt}`,
    productSlug: "fig",
    productName: "Fig",
    qty,
    unitPriceCents: 2000,
    customerName: "C",
    customerEmail: "c@example.com",
    status,
    createdAt,
  });
}

async function summary(ctx: unknown) {
  return run(orderSummaryForOwner, ctx);
}

describe("ordersForOwner", () => {
  test("a guest who is not the owner gets no rows", async () => {
    const { db } = fakeDb(5);
    const userId = await db.insert("User", { email: "someone@example.com" });
    const ctx = fakeCtx(db, userId, { PYLON_OWNER_EMAIL: OWNER });
    expect(await run(ordersForOwner, ctx, { tab: "open" })).toEqual({ authorized: false });
    expect(await summary(ctx)).toEqual({ authorized: false });
  });

  test("each tab pages through all of its orders, newest first, past the server's limit", async () => {
    const { db, ctx } = await setup(3);
    const want: Record<string, string[]> = { open: [], pending: [], fulfilled: [], cancelled: [] };
    const tabOf: Record<string, string> = { paid: "open", reserved: "open", pending: "pending", fulfilled: "fulfilled", cancelled: "cancelled" };
    const statuses = ["paid", "reserved", "pending", "fulfilled", "cancelled"];
    for (let i = 0; i < 40; i++) {
      // Lines of one cart can share a createdAt.
      const createdAt = new Date(Date.UTC(2026, 0, 1, 0, Math.floor(i / 4))).toISOString();
      const status = statuses[i % statuses.length];
      want[tabOf[status]].push(await addOrder(db, status, createdAt));
    }
    for (const tab of Object.keys(want)) {
      const seen: Array<{ id: string; createdAt: string }> = [];
      let after: PageCursor | null = null;
      for (let pages = 0; ; pages++) {
        if (pages > 100) throw new Error("the pages did not end");
        const answer = await run(ordersForOwner, ctx, after ? { tab, after, size: 4 } : { tab, size: 4 });
        seen.push(...answer.rows);
        if (!answer.next) break;
        after = answer.next;
      }
      expect(seen.map((o) => o.id).sort()).toEqual([...want[tab]].sort());
      const times = seen.map((o) => o.createdAt);
      expect(times).toEqual([...times].sort().reverse());
    }
    const s = await summary(ctx);
    expect(s.counts).toEqual({ open: 16, pending: 8, fulfilled: 8, cancelled: 8 });
    expect(s.stats.toFulfill).toBe(16);
  });
});

describe("sales totals", () => {
  test("follow every status change of every line, past the server's limit", async () => {
    const { ctx, table } = await setup(2);
    const items = [
      { slug: "fig", qty: 2 },
      { slug: "oak", qty: 1 },
    ];
    const cart = (orderGroupId: string, initialStatus: string) =>
      run(reserveCart, ctx, { orderGroupId, initialStatus, customerName: "C", customerEmail: "c@example.com", items });

    // A reserved cart is a sale at once: 2 × $20 + 1 × $35.
    await cart("reserved-1", "reserved");
    expect((await summary(ctx)).stats).toEqual({ toFulfill: 2, unitsSold: 3, revenueCents: 7500 });

    // A Stripe cart is a sale only once paid. Five carts give more lines than the server returns at once.
    for (let i = 0; i < 5; i++) await cart(`stripe-${i}`, "pending");
    expect((await summary(ctx)).stats.unitsSold).toBe(3);
    for (let i = 0; i < 4; i++) await run(markGroupPaid, ctx, { orderGroupId: `stripe-${i}` });
    expect((await summary(ctx)).stats).toEqual({ toFulfill: 10, unitsSold: 15, revenueCents: 37500 });

    // An expired cart returns its stock and is never a sale.
    await run(releaseGroup, ctx, { orderGroupId: "stripe-4" });
    expect(table("Order").filter((o) => o.orderGroupId === "stripe-4").every((o) => o.status === "cancelled")).toBe(true);
    expect((await summary(ctx)).stats.unitsSold).toBe(15);

    // Fulfilling keeps the sale. Cancelling a sale takes it back once.
    const fig = table("Order").find((o) => o.orderGroupId === "stripe-0" && o.productSlug === "fig")!;
    await run(fulfillOrder, ctx, { orderId: fig.id });
    await run(cancelOrder, ctx, { orderId: fig.id });
    await run(cancelOrder, ctx, { orderId: fig.id });
    expect((await summary(ctx)).stats).toEqual({ toFulfill: 9, unitsSold: 13, revenueCents: 33500 });

    // The totals match a sum over the rows.
    const sales = table("Order").filter((o) => ["paid", "reserved", "fulfilled"].includes(String(o.status)));
    expect(sales.reduce((n, o) => n + Number(o.qty), 0)).toBe(13);
    expect(sales.reduce((n, o) => n + Number(o.qty) * Number(o.unitPriceCents), 0)).toBe(33500);
  });

  test("start from the orders that exist before the first total is kept", async () => {
    const { db, ctx, table } = await setup(2);
    // Sales from before the shop kept totals: 5 × $20, past the server's limit. No SalesTotal row.
    for (let i = 0; i < 5; i++) await addOrder(db, ["paid", "reserved", "fulfilled"][i % 3], `2026-01-01T00:0${i}:00.000Z`);
    await addOrder(db, "pending", "2026-01-01T00:06:00.000Z");
    await addOrder(db, "cancelled", "2026-01-01T00:07:00.000Z");
    expect(table("SalesTotal")).toHaveLength(0);
    expect((await summary(ctx)).stats).toMatchObject({ unitsSold: 5, revenueCents: 10000 });

    // The first change writes the row from the orders, with the change in it.
    const paid = table("Order").find((o) => o.status === "paid")!;
    await run(cancelOrder, ctx, { orderId: paid.id });
    expect(table("SalesTotal")).toMatchObject([{ units: 4, revenueCents: 8000 }]);
    expect((await summary(ctx)).stats).toMatchObject({ unitsSold: 4, revenueCents: 8000 });
  });

  test("an order that moves between sale statuses while the totals are read counts once", async () => {
    const { db } = await setup(2);
    for (let i = 0; i < 6; i++) await addOrder(db, i === 0 ? "paid" : "reserved", `2026-01-01T00:0${i}:00.000Z`);
    const first = (await db.query("Order", { status: "paid" }))[0];
    // Another transaction fulfills the paid order after the first read.
    let reads = 0;
    const reader = {
      lookup: db.lookup,
      async query(entity: string, filter: Record<string, unknown>) {
        const rows = await db.query(entity, filter);
        if (entity === "Order" && ++reads === 1) await db.update("Order", first.id, { status: "fulfilled" });
        return rows;
      },
    };
    expect(await readSalesTotal(reader)).toEqual({ units: 6, revenueCents: 12000 });
  });

  test("markGroupPaid and releaseGroup reach every line of a large cart", async () => {
    const { db, ctx, table } = await setup(2);
    for (let i = 0; i < 9; i++) await db.insert("Order", { orderGroupId: "big", productSlug: "fig", qty: 1, unitPriceCents: 2000, status: "pending", createdAt: "2026-01-01T00:00:00.000Z" });
    for (let i = 0; i < 7; i++) await db.insert("Order", { orderGroupId: "big2", productSlug: "fig", qty: 1, unitPriceCents: 2000, status: "pending", createdAt: "2026-01-01T00:00:00.000Z" });
    expect((await run(markGroupPaid, ctx, { orderGroupId: "big" })).updated).toBe(9);
    expect((await run(releaseGroup, ctx, { orderGroupId: "big2" })).restored).toBe(7);
    expect(table("Order").filter((o) => o.status === "pending")).toHaveLength(0);
  });
});
