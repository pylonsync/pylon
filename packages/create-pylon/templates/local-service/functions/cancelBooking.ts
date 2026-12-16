import { mutation, v } from "@pylonsync/functions";
import { BATCH, lockBooking } from "../lib/booking-lock";
import { emailMatchesOwner } from "../lib/owner";

// cancelBooking — owner-only. Marks the booking cancelled AND deletes its
// BookedSlot projection, which FREES the time: the deletion syncs to every open
// picker, so the slot becomes bookable again live.
export default mutation<{ bookingId: string }, { ok: boolean }>({
  auth: "user",
  args: { bookingId: v.id("Booking") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage bookings.");
    }
    const booking = await lockBooking(ctx, args.bookingId);
    if (booking.status === "cancelled") return { ok: true };

    // Booking and BookedSlot deny client writes. The owner check above is the
    // gate.
    await ctx.db.unsafe.update("Booking", args.bookingId, { status: "cancelled" });
    // Each pass deletes the slots it read, so the next query returns the rest.
    // Stop on an empty answer only: the server can return fewer than BATCH.
    for (;;) {
      const slots = (await ctx.db.unsafe.query("BookedSlot", {
        bookingId: args.bookingId,
        $limit: BATCH,
      })) as unknown as { id: string }[];
      if (slots.length === 0) break;
      for (const slot of slots) await ctx.db.unsafe.delete("BookedSlot", slot.id);
    }

    return { ok: true };
  },
});
