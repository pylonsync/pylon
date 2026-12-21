import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { GRACE_MS, NOT_CANCELLED, coversOf, parseDay } from "../lib/book-query";
import { siteConfig } from "../lib/site.config";
import type { BookSummaryResult } from "../lib/reservation";

const DAY_MS = 86_400_000;
/** The most days the day strip can ask about. */
const MAX_DAYS = 21;

// reservationSummaryForOwner — the numbers on the owner dashboard: the tables
// booked on each day of the strip and the stat cards. Each number is a count
// in the database, so no reservation row is loaded. Owner-only, like
// reservationsForOwner.
export default query({
  auth: "user",
  args: {
    days: v.array(v.object({ key: v.string(), from: v.string(), to: v.string() })),
    today: v.object({ key: v.string(), from: v.string(), to: v.string() }),
  },
  async handler(ctx, args): Promise<BookSummaryResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    const nowMs = Date.now();
    const maxParty = siteConfig.reservations.maxPartySize;
    // Reservation denies all client reads. The owner check above is the gate.
    const db = ctx.db.unsafe;
    const count = (filter: Record<string, unknown>) => db.count("Reservation", filter);

    const tablesByDay: Record<string, number> = {};
    for (const raw of args.days.slice(0, MAX_DAYS)) {
      const day = parseDay(raw);
      if (day) tablesByDay[day.key] = await count({ status: NOT_CANCELLED, startsAt: { $gte: day.from, $lt: day.to } });
    }

    const today = parseDay(args.today);
    const tonight = today ? { status: NOT_CANCELLED, startsAt: { $gte: today.from, $lt: today.to } } : null;
    const upcoming = { status: NOT_CANCELLED, startsAt: { $gte: new Date(nowMs - GRACE_MS).toISOString() } };
    const week = {
      status: NOT_CANCELLED,
      startsAt: { $gte: new Date(nowMs - GRACE_MS).toISOString(), $lt: new Date(nowMs + 7 * DAY_MS).toISOString() },
    };

    return {
      authorized: true,
      tablesByDay,
      stats: {
        tonight: tonight ? await count(tonight) : 0,
        tonightCovers: tonight ? await coversOf(db, tonight, maxParty) : 0,
        weekCovers: await coversOf(db, week, maxParty),
        upcoming: await count(upcoming),
        pending: await count({ ...upcoming, status: "pending" }),
      },
    };
  },
});
