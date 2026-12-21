import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { pageByKey, pageSize, parseCursor } from "../lib/key-page";
import { BOOK_PAGE, NOT_CANCELLED, parseDay } from "../lib/book-query";
import type { BookPageResult, ReservationRow } from "../lib/reservation";

// reservationsForOwner — one page of one day's book, INCLUDING the guest's
// name/email/phone + notes. The one function allowed to return that PII,
// gated to the configured owner (PYLON_OWNER_EMAIL via ctx.env).
// reservationSummaryForOwner returns the numbers for the day strip and the
// stat cards.
//
// The dashboard calls it with `callFn` and loads it again whenever the live,
// public ReservationSlot set changes, so new reservations and cancellations
// show without a reload, while contact details never travel over entity sync.
export default query({
  auth: "user",
  args: {
    day: v.object({ key: v.string(), from: v.string(), to: v.string() }),
    after: v.optional(v.object({ at: v.string(), id: v.string() })),
    size: v.optional(v.int()),
  },
  async handler(ctx, args): Promise<BookPageResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    const day = parseDay(args.day);
    if (!day) return { authorized: true, rows: [], next: null };

    // Reservation denies all client reads. The owner check above is the gate.
    const page = await pageByKey<ReservationRow>(ctx.db.unsafe, {
      entity: "Reservation",
      filter: { startsAt: { $gte: day.from, $lt: day.to } },
      key: "startsAt",
      keyType: "datetime",
      dir: "asc",
      size: pageSize(args.size, BOOK_PAGE),
      after: parseCursor(args.after),
    });

    // The tables taken at each seating on the page, counted in the database,
    // so the number is right when the rest of a seating is on the next page.
    const taken = new Map<string, number>();
    for (const row of page.rows) {
      if (!taken.has(row.startsAt)) {
        taken.set(row.startsAt, await ctx.db.unsafe.count("Reservation", { startsAt: row.startsAt, status: NOT_CANCELLED }));
      }
    }
    return {
      authorized: true,
      rows: page.rows.map((row) => ({ ...row, tablesTaken: taken.get(row.startsAt) ?? 0 })),
      next: page.next,
    };
  },
});
