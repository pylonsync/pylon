import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/** Rows a server function reads at a time when it changes or deletes many. */
export const BATCH = 200;

export interface LockedBooking {
  id: string;
  startsAt: string;
  status: string;
}

/**
 * Lock one booking for the rest of the transaction and read it again.
 *
 * confirmBooking and cancelBooking both call this first, so a
 * booking cannot be confirmed while another request cancels it.
 */
export async function lockBooking(ctx: Ctx, bookingId: string): Promise<LockedBooking> {
  await ctx.db.advisoryLock(`booking:${bookingId}`);
  // Booking denies every client read. The caller's owner check is the gate.
  const row = (await ctx.db.unsafe.get("Booking", bookingId)) as LockedBooking | null;
  if (!row) throw ctx.error("NOT_FOUND", "Booking not found.");
  return row;
}
