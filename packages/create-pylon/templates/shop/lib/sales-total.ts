import type { MutationCtx } from "@pylonsync/functions";
import { BATCH } from "./order-lock";
import { isSale, SALE_STATUSES } from "./shop";

type Ctx = Pick<MutationCtx, "db">;

/** The part of `ctx.db.unsafe` that reads the totals. */
interface TotalsReader {
  lookup(entity: string, field: string, value: string): Promise<Record<string, unknown> | null>;
  query(entity: string, filter: Record<string, unknown>): Promise<Record<string, unknown>[]>;
}

const KEY = "all";

/**
 * Add a change to the sales totals: `units` and `cents` are negative when a
 * sale is cancelled. Call it in the same transaction that changes the order
 * status, after the cart and product locks and after the order rows change.
 */
export async function addToSalesTotal(ctx: Ctx, units: number, cents: number): Promise<void> {
  if (units === 0 && cents === 0) return;
  await ctx.db.advisoryLock("shop_sales_total");
  // SalesTotal denies every client read and write. The caller's own checks
  // are the gate.
  const row = (await ctx.db.unsafe.lookup("SalesTotal", "key", KEY)) as
    | { id: string; units: number; revenueCents: number }
    | null;
  if (row) {
    await ctx.db.unsafe.update("SalesTotal", row.id, {
      units: row.units + units,
      revenueCents: row.revenueCents + cents,
    });
  } else {
    // The first change. Orders can exist from before the totals were kept,
    // so the row starts from the sum of the sales. The order rows already
    // have this change, so the sum includes it.
    const sum = await sumOfSales(ctx.db.unsafe);
    await ctx.db.unsafe.insert("SalesTotal", { key: KEY, units: sum.units, revenueCents: sum.revenueCents });
  }
}

/**
 * The units and revenue of every sale, read from the order rows a page at a
 * time. Used only while no SalesTotal row exists. One query covers every
 * sale status and pages by id, so an order whose status changes from one
 * sale status to another while the pages are read counts once.
 */
async function sumOfSales(db: TotalsReader): Promise<{ units: number; revenueCents: number }> {
  let units = 0;
  let revenueCents = 0;
  // Stop on an empty answer only: the server can return fewer rows than
  // BATCH when its PYLON_QUERY_MAX_LIMIT is lower.
  for (let lastId = ""; ; ) {
    const page = (await db.query("Order", {
      status: { $in: [...SALE_STATUSES] },
      id: { $gt: lastId },
      $order: { id: "asc" },
      $limit: BATCH,
    })) as unknown as { id: string; qty: number; unitPriceCents: number }[];
    if (page.length === 0) break;
    for (const line of page) {
      units += Number(line.qty);
      revenueCents += Number(line.qty) * Number(line.unitPriceCents);
    }
    lastId = page[page.length - 1].id;
  }
  return { units, revenueCents };
}

/** The change to the totals when one order line moves from `from` to `to`. */
export function salesChange(
  line: { qty: number; unitPriceCents: number },
  from: string | null,
  to: string,
): { units: number; cents: number } {
  const sign = (isSale(to) ? 1 : 0) - (from !== null && isSale(from) ? 1 : 0);
  return { units: sign * line.qty, cents: sign * line.qty * line.unitPriceCents };
}

/**
 * The sales totals. Before the first change writes the row, they are the
 * sum of the order rows.
 */
export async function readSalesTotal(db: TotalsReader): Promise<{ units: number; revenueCents: number }> {
  const row = await db.lookup("SalesTotal", "key", KEY);
  if (!row) return sumOfSales(db);
  return { units: Number(row.units ?? 0), revenueCents: Number(row.revenueCents ?? 0) };
}
