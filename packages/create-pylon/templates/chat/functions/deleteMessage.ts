import { mutation, v } from "@pylonsync/functions";

/**
 * Deletes one of the caller's own messages. A server call, so the client
 * reports success only after the server has deleted the row.
 */
export default mutation({
  auth: "guest",
  args: { messageId: v.string() },
  async handler(ctx, { messageId }): Promise<{ ok: true }> {
    const userId = ctx.auth.userId;
    if (!userId) throw ctx.error("AUTH_REQUIRED", "Start a guest session first.");
    const message = await ctx.db.get("Message", messageId);
    if (!message) throw ctx.error("NOT_FOUND", "The message no longer exists.");
    if (message.authorId !== userId) throw ctx.error("FORBIDDEN", "You can delete only your own messages.");
    // The Message policy denies client deletes, so this uses the server-trust
    // surface. The author check above is the gate.
    // A concurrent delete can remove the row after the read above. Then this
    // delete changes nothing, and the caller must not report success.
    const deleted = await ctx.db.unsafe.delete("Message", messageId);
    if (!deleted) throw ctx.error("NOT_FOUND", "The message no longer exists.");
    return { ok: true };
  },
});
