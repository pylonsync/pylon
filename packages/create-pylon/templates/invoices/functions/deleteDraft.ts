import { mutation, v } from "@pylonsync/functions";

const BATCH = 200;

/**
 * Delete a draft invoice and its lines, in one transaction.
 *
 * Only a draft can be deleted. A sent invoice is a document a client holds, so
 * it is voided instead and keeps its number. A draft has no payments:
 * `recordPayment` refuses them.
 */
export default mutation<{ invoiceId: string }, { ok: true; lines: number }>({
  auth: "user",
  args: { invoiceId: v.id("Invoice") },
  async handler(ctx, args) {
    const invoice = await ctx.db.get("Invoice", args.invoiceId);
    if (!invoice) throw ctx.error("NOT_FOUND", "Invoice not found.");
    if (invoice.status !== "draft") {
      throw ctx.error("INVALID_ARGS", "Only a draft can be deleted. Void a sent invoice.");
    }

    let lines = 0;
    for (;;) {
      const rows = await ctx.db.query("LineItem", { invoiceId: args.invoiceId, $limit: BATCH });
      for (const row of rows) await ctx.db.delete("LineItem", String(row.id));
      lines += rows.length;
      if (rows.length < BATCH) break;
    }
    await ctx.db.delete("Invoice", args.invoiceId);
    return { ok: true, lines } as const;
  },
});
