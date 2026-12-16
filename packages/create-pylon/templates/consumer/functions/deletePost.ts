import { mutation, v } from "@pylonsync/functions";

const BATCH = 200;

/**
 * Delete your own post with its comments, likes and saves, in one transaction.
 * Those rows point at the post by id, so a delete of the post alone would
 * leave them behind.
 */
export default mutation<{ postId: string }, { ok: true }>({
  // Guest sessions count: a visitor can delete what they posted.
  auth: "guest",
  args: { postId: v.string() },
  async handler(ctx, args) {
    const userId = ctx.auth.userId;
    if (!userId) throw ctx.error("AUTH_REQUIRED", "Open the app to start a session first.");
    // addComment takes the same lock, so no comment lands on the post between
    // the deletes below and the delete of the post.
    await ctx.db.advisoryLock(`post:${args.postId}`);
    const post = await ctx.db.get("Post", args.postId);
    if (!post) throw ctx.error("NOT_FOUND", "That post was deleted.");
    if (post.authorId !== userId) throw ctx.error("POLICY_DENIED", "You can delete only your own posts.");

    // The checks above are the gate. The policies refuse client deletes of
    // other people's comments, likes and saves, so these deletes write past them.
    for (const entity of ["Comment", "Like", "Save"] as const) {
      for (;;) {
        const rows = await ctx.db.unsafe.query(entity, { postId: args.postId, $limit: BATCH });
        for (const row of rows) await ctx.db.unsafe.delete(entity, String(row.id));
        if (rows.length < BATCH) break;
      }
    }
    await ctx.db.unsafe.delete("Post", args.postId);
    return { ok: true };
  },
});
