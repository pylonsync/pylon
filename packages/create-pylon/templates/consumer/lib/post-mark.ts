// The shared body of likePost and savePost. A like or a save points at a
// post by id, so it is written under the post's lock after a check that the
// post exists. deletePost takes the same lock, so neither can outlive the post.

import type { MutationCtx } from "@pylonsync/functions";

export async function markPost(ctx: MutationCtx, entity: "Like" | "Save", postId: string): Promise<{ id: string }> {
  const userId = ctx.auth.userId;
  if (!userId) throw ctx.error("AUTH_REQUIRED", "Open the app to start a session first.");
  await ctx.db.advisoryLock(`post:${postId}`);
  const post = await ctx.db.get("Post", postId);
  if (!post) throw ctx.error("NOT_FOUND", "That post was deleted.");
  // One like and one save per person per post. A second tap returns the first row.
  const [existing] = await ctx.db.query(entity, { userId, postId, $limit: 1 });
  if (existing) return { id: String(existing.id) };
  // The policy refuses client inserts. The checks above are the gate.
  const id = await ctx.db.unsafe.insert(entity, { userId, postId, createdAt: new Date().toISOString() });
  return { id };
}
