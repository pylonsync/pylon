import { mutation, v } from "@pylonsync/functions";
import { requireMember } from "../lib/access";
import { nextActivityAt } from "../lib/activity";
import { LIMITS } from "../lib/requests";

/** Comment on a request. Any member can, on a request in any status. */
export default mutation<{ requestId: string; text: string }, { ok: true; id: string }>({
  auth: "user",
  args: { requestId: v.id("Request"), text: v.string() },
  async handler(ctx, args) {
    const caller = await requireMember(ctx);
    const text = args.text.trim();
    if (!text) throw ctx.error("INVALID_ARGS", "Enter a comment.");
    if (text.length > LIMITS.comment) {
      throw ctx.error("INVALID_ARGS", `Keep the comment to ${LIMITS.comment} characters.`);
    }
    // The same lock as editRequest and decideRequest: activities on one
    // request are written one after the other, so each one reads the
    // latest activity before it (see nextActivityAt).
    await ctx.db.advisoryLock(`request:${args.requestId}`);
    if (!(await ctx.db.unsafe.get("Request", args.requestId))) {
      throw ctx.error("NOT_FOUND", "This request no longer exists.");
    }
    // Activity denies client writes. The membership check is the gate.
    const id = await ctx.db.unsafe.insert("Activity", {
      requestId: args.requestId,
      actorId: caller.userId,
      actorName: caller.name,
      kind: "commented",
      text,
      createdAt: await nextActivityAt(ctx, args.requestId),
    });
    return { ok: true, id: id as string } as const;
  },
});
