import { mutation, v } from "@pylonsync/functions";
import { lockDraft } from "../lib/invoice-lock";

const BATCH = 200;

/**
 * Delete a draft invoice and its lines, in one transaction.
 *
 * Only a draft can be deleted. A sent invoice is a document a client holds, so
 * it is voided instead and keeps its number.
 */
export default mutation<{ invoiceId: string }, { ok: true; lines: number }>({
  auth: "user",
  args: { invoiceId: v.id("Invoice") },
  async handler(ctx, args) {
    // createInvoice reads every number of the year under this lock, so a
    // delete cannot shift its pages and make it reuse a number.
    await ctx.db.advisoryLock("invoice-number");
    // The lock keeps the draft from being sent or given a new line while its
    // lines are deleted.
    await lockDraft(ctx, args.invoiceId);
    // recordPayment refuses a draft and setInvoiceStatus never makes an issued
    // invoice a draft again, so this holds. The check keeps a payment from
    // losing its invoice if either rule changes.
    if ((await ctx.db.query("Payment", { invoiceId: args.invoiceId, $limit: 1 })).length > 0) {
      throw ctx.error("INVALID_ARGS", "This invoice has payments. Void it instead.");
    }

    // The LineItem policy denies client writes, so lines are deleted through
    // the server-trust surface. lockDraft above is the gate.
    let lines = 0;
    for (;;) {
      // Deleted rows stop matching, so each read returns the next batch. The
      // server can return fewer rows than $limit, so only an empty read ends.
      const rows = await ctx.db.query("LineItem", { invoiceId: args.invoiceId, $limit: BATCH });
      if (rows.length === 0) break;
      for (const row of rows) await ctx.db.unsafe.delete("LineItem", String(row.id));
      lines += rows.length;
    }
    // The Invoice policy denies client deletes. lockDraft above is the gate.
    await ctx.db.unsafe.delete("Invoice", args.invoiceId);
    return { ok: true, lines } as const;
  },
});
