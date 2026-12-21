import { mutation, v } from "@pylonsync/functions";
import { lockDraft } from "../lib/invoice-lock";

/** Remove a line from a draft invoice. */
export default mutation<{ lineId: string }, { ok: true }>({
  auth: "user",
  args: { lineId: v.id("LineItem") },
  async handler(ctx, args) {
    const line = await ctx.db.get("LineItem", args.lineId);
    if (!line) return { ok: true } as const;
    await lockDraft(ctx, String(line.invoiceId));
    // The LineItem policy denies client writes, so this uses the server-trust
    // surface. lockDraft above is the gate.
    await ctx.db.unsafe.delete("LineItem", args.lineId);
    return { ok: true } as const;
  },
});
