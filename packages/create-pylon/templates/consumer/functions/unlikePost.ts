import { mutation, v } from "@pylonsync/functions";
import { unmarkPost } from "../lib/post-mark";

/** Remove your like of a post. A post with no like from you is no change. */
export default mutation<{ postId: string; userId: string }, { deleted: string[] }>({
  auth: "guest",
  args: { postId: v.string(), userId: v.string() },
  handler: (ctx, args) => unmarkPost(ctx, "Like", args.postId, args.userId),
});
