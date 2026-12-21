import { query, v } from "@pylonsync/functions";
import { parseCleanupProgress, parseSettledInvoices, recordedCustomerIds, type CleanupJob } from "../lib/workspace-billing";

// Internal: the WorkspaceCleanup jobs that are due, with their Stripe
// customers, for cleanupDeletedWorkspaces.
export default query<{ now: string; limit: number }, CleanupJob[]>({
  internal: true,
  args: { now: v.string(), limit: v.int() },
  async handler(ctx, args) {
    const rows = await ctx.db.unsafe.query("WorkspaceCleanup", {
      nextAttemptAt: { $lte: args.now },
      $order: { nextAttemptAt: "asc" },
      $limit: args.limit,
    });
    const jobs: CleanupJob[] = [];
    for (const row of rows) {
      const orgId = String(row.orgId);
      jobs.push({
        id: String(row.id),
        orgId,
        deletedAt: String(row.deletedAt),
        refundSince: String(row.refundSince ?? row.deletedAt),
        attempts: Number(row.attempts ?? 0),
        customerIds: await recordedCustomerIds(ctx, orgId),
        progress: parseCleanupProgress(row.progress),
        settledInvoices: parseSettledInvoices(row.settledInvoices),
        ...(row.roundStartedAt ? { roundStartedAt: String(row.roundStartedAt) } : {}),
      });
    }
    return jobs;
  },
});
