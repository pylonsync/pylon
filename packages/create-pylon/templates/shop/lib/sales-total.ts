import type { MutationCtx } from "@pylonsync/functions";
import { isSale } from "./shop";

type Ctx = Pick<MutationCtx, "db">;

const KEY = "all";

/**
 * Add a change to the sales totals: `units` and `cents` are negative when a
 * sale is cancelled. Call it in the same transaction that changes the order
 * status, after the cart and product locks.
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
    await ctx.db.unsafe.insert("SalesTotal", { key: KEY, units, revenueCents: cents });
  }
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

/** The sales totals, or zeros before the first sale. */
export async function readSalesTotal(db: {
  lookup(entity: string, field: string, value: string): Promise<Record<string, unknown> | null>;
}): Promise<{ units: number; revenueCents: number }> {
  const row = await db.lookup("SalesTotal", "key", KEY);
  return { units: Number(row?.units ?? 0), revenueCents: Number(row?.revenueCents ?? 0) };
}
