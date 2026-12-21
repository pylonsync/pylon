import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/** Rows a server function reads at a time when it changes or deletes many. */
export const BATCH = 200;

export interface LockedReservation {
  id: string;
  startsAt: string;
  status: string;
}

/**
 * Lock one reservation for the rest of the transaction and read it again.
 *
 * confirmReservation and cancelReservation both call this first, so a
 * reservation cannot be confirmed while another request cancels it.
 */
export async function lockReservation(ctx: Ctx, reservationId: string): Promise<LockedReservation> {
  await ctx.db.advisoryLock(`reservation:${reservationId}`);
  // Reservation denies every client read. The caller's owner check is the gate.
  const row = (await ctx.db.unsafe.get("Reservation", reservationId)) as LockedReservation | null;
  if (!row) throw ctx.error("NOT_FOUND", "Reservation not found.");
  return row;
}
