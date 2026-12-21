import { query } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { readSalesTotal } from "../lib/sales-total";
import { ORDER_TABS, tabStatuses, type OrderSummaryResult, type OrderTab } from "../lib/shop";

// orderSummaryForOwner — the numbers on the owner dashboard: the size of each
// tab, counted in the database, and the sales totals that the order functions
// keep (lib/sales-total.ts). No order row is loaded. Owner-only, like
// ordersForOwner.
export default query({
  auth: "user",
  async handler(ctx): Promise<OrderSummaryResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    // Order and SalesTotal deny all client reads. The owner check above is
    // the gate.
    const counts = {} as Record<OrderTab, number>;
    for (const tab of ORDER_TABS) {
      counts[tab.value] = await ctx.db.unsafe.count("Order", { status: { $in: tabStatuses(tab.value) } });
    }
    const totals = await readSalesTotal(ctx.db.unsafe);
    return {
      authorized: true,
      counts,
      stats: { toFulfill: counts.open, unitsSold: totals.units, revenueCents: totals.revenueCents },
    };
  },
});
