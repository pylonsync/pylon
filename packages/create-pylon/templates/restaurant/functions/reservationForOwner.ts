import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import type { ReservationResult, ReservationRow } from "../lib/reservation";

// reservationForOwner — one reservation by id, with the guest's details. The
// dashboard reads it when the reservation in its sheet or cancel dialog is no
// longer in the loaded rows, so those show its current status. Owner-only,
// like reservationsForOwner.
export default query({
  auth: "user",
  args: { reservationId: v.string() },
  async handler(ctx, args): Promise<ReservationResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    // Reservation denies all client reads. The owner check above is the gate.
    const row = await ctx.db.unsafe.get("Reservation", args.reservationId);
    return { authorized: true, reservation: (row as ReservationRow | null) ?? null };
  },
});
