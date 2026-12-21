import { mutation, v } from "@pylonsync/functions";
import { markPost } from "../lib/post-mark";

/** Like a post. The post must exist. A second like returns the first one. */
export default mutation<{ postId: string; userId: string }, { id: string }>({
  // Guest sessions count: a visitor can like without signing up.
  auth: "guest",
  args: { postId: v.string(), userId: v.string() },
  handler: (ctx, args) => markPost(ctx, "Like", args.postId, args.userId),
});
