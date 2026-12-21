import { mutation, v } from "@pylonsync/functions";
import { isValidStatus } from "../lib/billing";
import { lockInvoice } from "../lib/invoice-lock";

/**
 * Move an invoice between draft, sent, paid, and void.
 *
 * "overdue" is deliberately NOT settable — it's derived from the due date and
 * the balance (lib/billing.ts), so there is no column to fall out of date and
 * no nightly job to run.
 *
 * Sending stamps the issue date if it's missing, because "sent" with no issue
 * date is a document that can't be aged.
 */
export default mutation<{ invoiceId: string; status: string }, { ok: true }>({
  auth: "user",
  args: { invoiceId: v.id("Invoice"), status: v.string() },
  async handler(ctx, args) {
    if (!isValidStatus(args.status)) {
      throw ctx.error("INVALID_ARGS", `Unknown status "${args.status}".`);
    }

    // Serializes with deleteDraft and the line and payment functions.
    const invoice = await lockInvoice(ctx, args.invoiceId);
    // A sent invoice is a document the client holds. It keeps its lines and
    // payments, so it never becomes an editable or deletable draft again.
    if (args.status === "draft" && invoice.status !== "draft") {
      throw ctx.error("INVALID_ARGS", "A sent invoice cannot return to draft. Void it and create another.");
    }
    // Leaving draft is final, so an empty draft stays a draft. Delete it instead.
    if (invoice.status === "draft" && args.status !== "draft") {
      const lines = await ctx.db.query("LineItem", { invoiceId: args.invoiceId, $limit: 1 });
      if (lines.length === 0) {
        throw ctx.error("INVALID_ARGS", "This draft has no lines. Add a line, or delete the draft.");
      }
    }

    const now = new Date().toISOString();
    const patch: Record<string, unknown> = {
      status: args.status,
      updatedAt: now,
    };
    if (args.status === "sent" && !invoice.issueDate) patch.issueDate = now;

    await ctx.db.update("Invoice", args.invoiceId, patch);
    return { ok: true } as const;
  },
});
