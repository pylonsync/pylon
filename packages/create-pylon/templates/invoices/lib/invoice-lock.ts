import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/**
 * Lock one invoice for the rest of the transaction and read it again.
 *
 * Every mutation that changes an invoice, its lines, or its payments calls
 * this first. Two calls for the same invoice run one after the other, so a
 * draft cannot be sent while `deleteDraft` deletes it, and a line cannot be
 * added to a draft that is being deleted.
 */
export async function lockInvoice(ctx: Ctx, invoiceId: string) {
  await ctx.db.advisoryLock(`invoice:${invoiceId}`);
  const invoice = await ctx.db.get("Invoice", invoiceId);
  if (!invoice) throw ctx.error("NOT_FOUND", "Invoice not found.");
  return invoice;
}

/** `lockInvoice`, and refuse an invoice that is no longer a draft. */
export async function lockDraft(ctx: Ctx, invoiceId: string) {
  const invoice = await lockInvoice(ctx, invoiceId);
  if (invoice.status !== "draft") {
    throw ctx.error("INVALID_ARGS", "Only a draft can change. This invoice was sent.");
  }
  return invoice;
}
