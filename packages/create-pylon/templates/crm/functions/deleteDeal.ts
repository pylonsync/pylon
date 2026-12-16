import { mutation, v } from "@pylonsync/functions";

const BATCH = 200;

/**
 * Delete a deal and every activity logged on it, in one transaction.
 *
 * The activity rows point at the deal by id, so deleting the deal alone would
 * leave them behind with a dangling `dealId`.
 */
export default mutation<{ dealId: string }, { ok: true; activities: number }>({
  auth: "user",
  args: { dealId: v.id("Deal") },
  async handler(ctx, args) {
    // moveDeal and logActivity take the same lock, so no activity lands on
    // the deal between the reads below and its deletion.
    await ctx.db.advisoryLock(`deal:${args.dealId}`);
    const deal = await ctx.db.get("Deal", args.dealId);
    if (!deal) throw ctx.error("NOT_FOUND", "Deal not found.");

    let activities = 0;
    for (;;) {
      // Deleted rows stop matching, so each read returns the next batch. The
      // server can return fewer rows than $limit, so only an empty read ends.
      const rows = await ctx.db.query("Activity", { dealId: args.dealId, $limit: BATCH });
      if (rows.length === 0) break;
      for (const row of rows) await ctx.db.delete("Activity", String(row.id));
      activities += rows.length;
    }
    await ctx.db.delete("Deal", args.dealId);
    return { ok: true, activities } as const;
  },
});
