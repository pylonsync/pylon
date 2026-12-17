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
    await ctx.db.unsafe.delete("Generation", args.id);
    return { ok: true } as const;
  },
});
