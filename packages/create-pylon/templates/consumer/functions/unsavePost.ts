import { mutation, v } from "@pylonsync/functions";
import { unmarkPost } from "../lib/post-mark";

/** Remove your save of a post. A post with no save from you is no change. */
export default mutation<{ postId: string }, { deleted: string[] }>({
  auth: "guest",
  args: { postId: v.string() },
  handler: (ctx, args) => unmarkPost(ctx, "Save", args.postId),
});
