import { mutation, v } from "@pylonsync/functions";
import { lockBooking } from "../lib/booking-lock";
import { emailMatchesOwner } from "../lib/owner";

// confirmBooking — owner-only. Marks a pending booking confirmed. The BookedSlot
// already exists (createBooking wrote it), so the time stays held. Mutations DO
// have `ctx.error`, so the non-owner deny throws a typed error here.
export default mutation<{ bookingId: string }, { ok: boolean }>({
  auth: "user",
  args: { bookingId: v.id("Booking") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage bookings.");
    }
    const booking = await lockBooking(ctx, args.bookingId);
    if (booking.status === "cancelled") {
      throw ctx.error("INVALID_ARGS", "This booking was cancelled. A cancelled booking cannot be confirmed.");
    }
    // Booking denies client writes. The owner check above is the gate.
    await ctx.db.unsafe.update("Booking", args.bookingId, { status: "confirmed" });
    return { ok: true };
  },
});
