import { mutation, v } from "@pylonsync/functions";
import { parseRestoredCredits } from "../lib/workspace-billing";

// Internal: saves that the cleanup job gave back the customer credit of an
// invoice (lib/workspace-billing.ts, restoreInvoiceCredit), so a later run
// does not read the customer's balance again for it. The list stays until
// the job ends.
export default mutation<{ id: string; invoiceId: string }, { saved: boolean }>({
  internal: true,
  args: { id: v.string(), invoiceId: v.string() },
  async handler(ctx, args) {
    const job = await ctx.db.unsafe.get("WorkspaceCleanup", args.id);
    if (!job) return { saved: false };
    const restored = parseRestoredCredits(job.restoredCredits);
    if (restored.includes(args.invoiceId)) return { saved: true };
    await ctx.db.unsafe.update("WorkspaceCleanup", args.id, { restoredCredits: [...restored, args.invoiceId] });
    return { saved: true };
  },
});
