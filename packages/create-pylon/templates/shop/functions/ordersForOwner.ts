import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { pageByKey, pageSize, parseCursor } from "../lib/key-page";
import { ORDER_PAGE, ORDER_TABS, tabStatuses, type OrderPageResult, type OrderRow, type OrderTab } from "../lib/shop";

// ordersForOwner — one page of one dashboard tab, newest first, INCLUDING the
// customer's name + email. The one function allowed to return that PII,
// gated to the configured owner (PYLON_OWNER_EMAIL via ctx.env).
// orderSummaryForOwner returns the counts for the tabs and stat cards.
//
// The dashboard calls it with `callFn` and loads it again whenever the live,
// public Product set changes (stock moves on every order), so new orders show
// without a reload, while contact details never travel over entity sync.
export default query({
  auth: "user",
  args: {
    tab: v.string(),
    after: v.optional(v.object({ at: v.string(), id: v.string() })),
    size: v.optional(v.int()),
  },
  async handler(ctx, args): Promise<OrderPageResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    const tab = (ORDER_TABS.find((t) => t.value === args.tab)?.value ?? "open") as OrderTab;

    // Order denies all client reads. The owner check above is the gate.
    const page = await pageByKey<OrderRow>(ctx.db.unsafe, {
      entity: "Order",
      filter: { status: { $in: tabStatuses(tab) } },
      key: "createdAt",
      keyType: "datetime",
      dir: "desc",
      size: pageSize(args.size, ORDER_PAGE),
      after: parseCursor(args.after),
    });
    return { authorized: true, tab, rows: page.rows, next: page.next };
  },
});
