import { mutation, v } from "@pylonsync/functions";
import { lockDraft } from "../lib/invoice-lock";

/**
 * Add a line to a draft invoice, or change one of its lines.
 *
 * Lines change only through this function and `removeLineItem`, so a sent
 * invoice keeps the lines the client received.
 */
export default mutation<
  {
    invoiceId: string;
    lineId?: string;
    description: string;
    quantityMilli: number;
    unitPriceCents: number;
  },
  { ok: true; id: string }
>({
  auth: "user",
  args: {
    invoiceId: v.id("Invoice"),
    lineId: v.optional(v.id("LineItem")),
    description: v.string(),
    quantityMilli: v.number(),
    unitPriceCents: v.number(),
  },
  async handler(ctx, args) {
    const description = args.description.trim();
    if (!description) throw ctx.error("INVALID_ARGS", "A line needs a description.");
    const quantityMilli = Math.round(args.quantityMilli);
    const unitPriceCents = Math.round(args.unitPriceCents);
    if (!Number.isFinite(quantityMilli) || quantityMilli <= 0) {
      throw ctx.error("INVALID_ARGS", "The quantity must be more than zero.");
    }
    // A negative price is a discount line.
    if (!Number.isFinite(unitPriceCents)) {
      throw ctx.error("INVALID_ARGS", "Enter a unit price.");
    }

    await lockDraft(ctx, args.invoiceId);
    const line = { description, quantityMilli, unitPriceCents };

    // The LineItem policy denies client writes, so these use the server-trust
    // surface. lockDraft above is the gate.
    if (args.lineId) {
      const existing = await ctx.db.get("LineItem", args.lineId);
      if (!existing || existing.invoiceId !== args.invoiceId) {
        throw ctx.error("NOT_FOUND", "Line not found.");
      }
      await ctx.db.unsafe.update("LineItem", args.lineId, line);
      return { ok: true, id: args.lineId } as const;
    }

    const [last] = await ctx.db.query("LineItem", {
      invoiceId: args.invoiceId,
      $order: { position: "desc" },
      $limit: 1,
    });
    const position = last ? Number(last.position ?? 0) + 1 : 0;
    const id = await ctx.db.unsafe.insert("LineItem", {
      ...line,
      invoiceId: args.invoiceId,
      position,
    });
    return { ok: true, id: id as string } as const;
  },
});
