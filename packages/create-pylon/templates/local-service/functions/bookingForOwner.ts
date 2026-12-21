import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import type { BookingResult, BookingRow } from "../lib/booking";

// bookingForOwner — one booking by id, with the customer details. The
// dashboard reads it when the booking in its sheet or cancel dialog is no
// longer in the loaded rows, so those show the booking's current status.
// Owner-only, like bookingsForOwner.
export default query({
  auth: "user",
  args: { bookingId: v.string() },
  async handler(ctx, args): Promise<BookingResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    // Booking denies all client reads. The owner check above is the gate.
    const row = await ctx.db.unsafe.get("Booking", args.bookingId);
    return { authorized: true, booking: (row as BookingRow | null) ?? null };
  },
});
