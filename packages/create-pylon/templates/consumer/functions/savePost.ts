import { mutation, v } from "@pylonsync/functions";
import { markPost } from "../lib/post-mark";

/** Save a post. The post must exist. A second save returns the first one. */
export default mutation<{ postId: string }, { id: string }>({
  // Guest sessions count: a visitor can save without signing up.
  auth: "guest",
  args: { postId: v.string() },
  handler: (ctx, args) => markPost(ctx, "Save", args.postId),
});
