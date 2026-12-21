import { mutation, v } from "@pylonsync/functions";
import { parseSettledInvoices } from "../lib/workspace-billing";

// Internal: saves that the cleanup job finished a part of a paid invoice,
// the payment refund ("refund:<invoice id>") or the credit restore
// ("credit:<invoice id>") (lib/workspace-billing.ts,
// settleNewSubscriptionPayments). A later run does not read Stripe again
// for it. The list stays until the job ends.
export default mutation<{ id: string; key: string }, { saved: boolean }>({
  internal: true,
  args: { id: v.string(), key: v.string() },
  async handler(ctx, args) {
    if (!/^(refund|credit):\S+$/.test(args.key)) throw new Error(`Not an invoice settlement key: ${args.key}`);
    const job = await ctx.db.unsafe.get("WorkspaceCleanup", args.id);
    if (!job) return { saved: false };
    const settled = parseSettledInvoices(job.settledInvoices);
    if (settled.includes(args.key)) return { saved: true };
    await ctx.db.unsafe.update("WorkspaceCleanup", args.id, { settledInvoices: [...settled, args.key] });
    return { saved: true };
  },
});
