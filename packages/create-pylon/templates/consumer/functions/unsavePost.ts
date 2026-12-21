import { mutation, v } from "@pylonsync/functions";
import { unmarkPost } from "../lib/post-mark";

/** Remove your save of a post. A post with no save from you is no change. */
export default mutation<{ postId: string; userId: string }, { deleted: string[] }>({
  auth: "guest",
  args: { postId: v.string(), userId: v.string() },
  handler: (ctx, args) => unmarkPost(ctx, "Save", args.postId, args.userId),
});
