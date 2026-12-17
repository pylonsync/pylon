import { mutation, v } from "@pylonsync/functions";

const BATCH = 200;

// Delete a conversation and its messages in one transaction. Only the owner
// can delete; a missing or foreign id returns `deleted: 0` without saying
// which. Every mutation that writes to a conversation takes the same lock,
// so no message lands in it between the reads below and its deletion.
export default mutation({
  auth: "guest",
  args: { conversationId: v.string() },
  async handler(ctx, args) {
    await ctx.db.advisoryLock(`conversation:${args.conversationId}`);
    const convo = (await ctx.db.unsafe.get("Conversation", args.conversationId)) as
      | { userId: string }
      | null;
    if (!convo || convo.userId !== ctx.auth.userId) return { ok: true, deleted: 0 };

    // Reads by conversation id and owner, in batches. Each pass deletes what
    // it read; the server can return fewer rows than $limit (it caps it at
    // PYLON_QUERY_MAX_LIMIT), so only an empty batch ends the loop.
    let deleted = 0;
    for (;;) {
      const messages = (await ctx.db.unsafe.query("Message", {
        conversationId: args.conversationId,
        userId: ctx.auth.userId,
        $limit: BATCH,
      })) as { id: string }[];
      for (const m of messages) await ctx.db.unsafe.delete("Message", m.id);
      deleted += messages.length;
      if (messages.length === 0) break;
    }
    await ctx.db.unsafe.delete("Conversation", args.conversationId);
    return { ok: true, deleted };
  },
});
