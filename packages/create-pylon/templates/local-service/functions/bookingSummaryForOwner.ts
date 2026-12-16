import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { parseInstant, tabQuery } from "../lib/bookings-query";
import { BOOKING_TABS, type BookingTab } from "../lib/bookings-view";
import { siteConfig } from "../lib/site.config";
import type { BookingSummaryResult } from "../lib/booking";

const DAY_MS = 86_400_000;

// bookingSummaryForOwner — the numbers on the owner dashboard: the size of
// each tab and the stat cards. Each number is a count in the database, so no
// booking row is loaded. Owner-only, like bookingsForOwner.
//
// `dayEnd` is the end of the owner's local day. The server cannot know the
// browser's time zone, so the dashboard sends it.
export default query({
  auth: "user",
  args: { dayEnd: v.optional(v.string()) },
  async handler(ctx, args): Promise<BookingSummaryResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    const nowMs = Date.now();
    const now = new Date(nowMs).toISOString();
    const dayEnd = parseInstant(args.dayEnd, nowMs, DAY_MS + 3_600_000) ?? new Date(nowMs + DAY_MS).toISOString();
    const weekEnd = new Date(nowMs + 7 * DAY_MS).toISOString();
    const upcoming = tabQuery("upcoming", now).filter;

    // Booking denies all client reads. The owner check above is the gate.
    const count = (filter: Record<string, unknown>) => ctx.db.unsafe.count("Booking", filter);

    const counts = {} as Record<BookingTab, number>;
    for (const t of BOOKING_TABS) counts[t.id] = await count(tabQuery(t.id, now).filter);

    let nextWeekUsd = 0;
    for (const service of siteConfig.services.items) {
      const booked = await count({ ...upcoming, serviceSlug: service.slug, startsAt: { $lt: weekEnd } });
      nextWeekUsd += booked * service.priceUsd;
    }

    return {
      authorized: true,
      counts,
      today: await count({ ...upcoming, startsAt: { $lt: dayEnd } }),
      nextWeekUsd,
    };
  },
});
