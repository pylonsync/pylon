// The shared bodies of likePost/savePost and unlikePost/unsavePost. A like or
// a save points at a post by id, so it is written under the post's lock after
// a check that the post exists. deletePost takes the same lock, so neither can
// outlive the post. The client sends both directions as function calls, one
// at a time per post, so the last tap sets the final state.
//
// Each call names the user who tapped (`userId`). A queued call can reach the
// server after another user signed in on the same device, so a call for
// another user than the signed-in one is refused.

import type { MutationCtx } from "@pylonsync/functions";

/** The signed-in user, when it is the user the call was made for. */
function caller(ctx: MutationCtx, madeFor: string): string {
  const userId = ctx.auth.userId;
  if (!userId) throw ctx.error("AUTH_REQUIRED", "Open the app to start a session first.");
  if (userId !== madeFor) {
    throw ctx.error("USER_CHANGED", "Another user signed in. The change was not saved.");
  }
  return userId;
}

export async function markPost(
  ctx: MutationCtx,
  entity: "Like" | "Save",
  postId: string,
  madeFor: string,
): Promise<{ id: string }> {
  const userId = caller(ctx, madeFor);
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

/** Remove the caller's like or save of a post. No row is no change. Returns
 *  the ids of the deleted rows: the client holds its state until they are
 *  gone from its replica (lib/mark-queue.ts). */
export async function unmarkPost(
  ctx: MutationCtx,
  entity: "Like" | "Save",
  postId: string,
  madeFor: string,
): Promise<{ deleted: string[] }> {
  const userId = caller(ctx, madeFor);
  await ctx.db.advisoryLock(`post:${postId}`);
  const deleted: string[] = [];
  // Stop only on an empty read: the server can return fewer rows than $limit.
  for (;;) {
    const rows = await ctx.db.query(entity, { userId, postId, $limit: 100 });
    if (rows.length === 0) break;
    for (const row of rows) {
      await ctx.db.delete(entity, String(row.id));
      deleted.push(String(row.id));
    }
  }
  return { deleted };
}
