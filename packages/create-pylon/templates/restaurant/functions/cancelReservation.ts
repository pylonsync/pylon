import { mutation, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { BATCH, lockReservation } from "../lib/reservation-lock";

// cancelReservation — owner-only. Marks the reservation cancelled AND deletes
// its ReservationSlot marker, which FREES a table at that seating: the deletion
// syncs to every open picker, so "tables left" ticks back up live.
export default mutation<{ reservationId: string }, { ok: boolean }>({
  auth: "user",
  args: { reservationId: v.id("Reservation") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage reservations.");
    }
    const reservation = await lockReservation(ctx, args.reservationId);
    if (reservation.status === "cancelled") return { ok: true };

    // Reservation and ReservationSlot deny client writes. The owner check
    // above is the gate.
    await ctx.db.unsafe.update("Reservation", args.reservationId, { status: "cancelled" });
    // Each pass deletes the markers it read, so the next query returns the
    // rest. Stop on an empty answer only: the server can return fewer than BATCH.
    for (;;) {
      const markers = (await ctx.db.unsafe.query("ReservationSlot", {
        reservationId: args.reservationId,
        $limit: BATCH,
      })) as unknown as { id: string }[];
      if (markers.length === 0) break;
      for (const marker of markers) await ctx.db.unsafe.delete("ReservationSlot", marker.id);
    }

    return { ok: true };
  },
});
