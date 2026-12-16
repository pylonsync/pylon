import type { MutationCtx } from "@pylonsync/functions";

/**
 * Lock ticket assignment for the rest of the transaction.
 *
 * Every mutation that sets or clears a ticket's assignee takes this lock and
 * then reads what it changes. Removing a teammate cannot then clear a ticket
 * that another agent has just reassigned, and a ticket cannot be assigned to
 * a teammate while that teammate is removed.
 */
export async function lockAssignments(ctx: Pick<MutationCtx, "db">): Promise<void> {
  await ctx.db.advisoryLock("ticket-assignment");
}
