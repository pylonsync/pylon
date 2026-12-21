import { mutation, v } from "@pylonsync/functions";

/**
 * Deletes one of the caller's generations from the gallery. A server call,
 * so the studio reports success only after the server has deleted the row.
 */
export default mutation<{ id: string }, { ok: true }>({
  auth: "user",
  args: { id: v.id("Generation") },
  async handler(ctx, args) {
    const g = (await ctx.db.unsafe.get("Generation", args.id)) as { userId: string } | null;
    if (!g || g.userId !== ctx.auth.userId) throw ctx.error("NOT_FOUND", "The generation no longer exists.");
    // The Generation policy denies client deletes, so this uses the
    // server-trust surface. The owner check above is the gate.
    // A concurrent delete can remove the row after the read above. Then this
    // delete changes nothing, and the caller must not report success.
    const deleted = await ctx.db.unsafe.delete("Generation", args.id);
    if (!deleted) throw ctx.error("NOT_FOUND", "The generation no longer exists.");
    return { ok: true } as const;
  },
});
