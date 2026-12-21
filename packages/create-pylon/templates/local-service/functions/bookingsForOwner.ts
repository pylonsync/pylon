import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { pageByKey, pageSize, parseCursor } from "../lib/key-page";
import { BOOKING_PAGE, tabQuery } from "../lib/bookings-query";
import { BOOKING_TABS, type BookingTab } from "../lib/bookings-view";
import type { BookingPageResult, BookingRow } from "../lib/booking";

// bookingsForOwner — one page of one dashboard tab, INCLUDING the customer
// name/email/phone. This is the one function allowed to return that PII, so
// it's gated to the configured owner (PYLON_OWNER_EMAIL via ctx.env).
// bookingSummaryForOwner returns the counts for the tabs and stat cards.
//
// The dashboard calls it with `callFn` and loads it again whenever the live,
// public BookedSlot set changes, so new bookings and cancellations show
// without a reload, while contact details never travel over entity sync.
export default query({
  auth: "user",
  args: {
    tab: v.string(),
    after: v.optional(v.object({ at: v.string(), id: v.string() })),
    size: v.optional(v.int()),
  },
  async handler(ctx, args): Promise<BookingPageResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    const tab = (BOOKING_TABS.find((t) => t.id === args.tab)?.id ?? "upcoming") as BookingTab;
    const { filter, dir } = tabQuery(tab, new Date().toISOString());

    // Booking denies all client reads. The owner check above is the gate.
    const page = await pageByKey<BookingRow>(ctx.db.unsafe, {
      entity: "Booking",
      filter,
      key: "startsAt",
      keyType: "datetime",
      dir,
      size: pageSize(args.size, BOOKING_PAGE),
      after: parseCursor(args.after),
    });
    return { authorized: true, tab, rows: page.rows, next: page.next };
  },
});
