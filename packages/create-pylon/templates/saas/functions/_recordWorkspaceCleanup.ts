import { mutation, v } from "@pylonsync/functions";
import { BATCH } from "../lib/project-lock";
import { nextCleanupStep, parseSettledInvoices, roundSettlements } from "../lib/workspace-billing";

// Internal: saves the result of one round of checks of a deleted workspace's
// Stripe customers (lib/workspace-billing.ts, runCleanup). After a round that
// succeeded, the next round starts with no progress and no saved refunds. A
// failed round keeps both. When the job ends, it deletes the job, the workspace's
// OrgStripeCustomer rows, and the subscription rows that webhooks added after
// the delete.
export default mutation<
  { id: string; error?: string; settled?: boolean; waiting?: string; roundStartedAt?: string },
  { done: boolean }
>({
  internal: true,
  args: {
    id: v.string(),
    error: v.optional(v.string()),
    // False while a payment or refund of a new subscription has not ended.
    settled: v.optional(v.boolean()),
    waiting: v.optional(v.string()),
    // When the round started. Required for a round that succeeded.
    roundStartedAt: v.optional(v.string()),
  },
  async handler(ctx, args) {
    if (args.error === undefined && args.roundStartedAt === undefined) {
      throw ctx.error("INVALID_ARGUMENT", "A round that succeeded needs roundStartedAt.");
    }
    const job = await ctx.db.unsafe.get("WorkspaceCleanup", args.id);
    if (!job) return { done: true };
    const step = nextCleanupStep(
      { deletedAt: String(job.deletedAt), attempts: Number(job.attempts ?? 0) },
      args.error === undefined
        ? { ok: true, settled: args.settled ?? true, roundStartedAt: Date.parse(String(args.roundStartedAt)) }
        : { ok: false },
      Date.now(),
    );
    if (!step.done) {
      await ctx.db.unsafe.update("WorkspaceCleanup", args.id, {
        attempts: step.attempts,
        nextAttemptAt: step.nextAttemptAt,
        lastError: args.error ?? null,
        ...(args.error === undefined
          ? {
              progress: {},
              roundStartedAt: null,
              waiting: args.waiting ?? null,
              settledInvoices: roundSettlements(parseSettledInvoices(job.settledInvoices)),
            }
          : {}),
      });
      return { done: false };
    }
    const orgId = String(job.orgId);
    for (const entity of ["OrgStripeCustomer", "StripeSubscription"]) {
      const filter = entity === "OrgStripeCustomer" ? { orgId } : { referenceId: orgId };
      // Deleted rows stop matching, so only an empty read ends the loop.
      for (;;) {
        const rows = await ctx.db.unsafe.query(entity, { ...filter, $limit: BATCH });
        if (rows.length === 0) break;
        for (const row of rows) await ctx.db.unsafe.delete(entity, String(row.id));
      }
    }
    await ctx.db.unsafe.delete("WorkspaceCleanup", args.id);
    return { done: true };
  },
});
