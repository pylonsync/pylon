import { mutation, v } from "@pylonsync/functions";
import { requireMember } from "../lib/access";
import { draftProblem, type RequestDraft } from "../lib/requests";

/**
 * File a request. Any member can. The server sets the status, the requester,
 * and the requester's name, so a client cannot file a request as someone
 * else or file one as approved.
 */
export default mutation<
  { title: string; details?: string | null; amountCents?: number | null; category: string },
  { ok: true; id: string }
>({
  auth: "user",
  args: {
    title: v.string(),
    details: v.optional(v.union(v.string(), v.null())),
    amountCents: v.optional(v.union(v.number(), v.null())),
    category: v.string(),
  },
  async handler(ctx, args) {
    const caller = await requireMember(ctx);
    const draft: RequestDraft = {
      title: args.title.trim(),
      details: args.details?.trim() || null,
      amountCents: typeof args.amountCents === "number" ? args.amountCents : null,
      // draftProblem refuses a category that is not in CATEGORIES.
      category: args.category as RequestDraft["category"],
    };
    const problem = draftProblem(draft);
    if (problem) throw ctx.error("INVALID_ARGS", problem);

    const now = new Date().toISOString();
    // Request and Activity deny client writes. The membership check and the
    // validation above are the gate.
    const id = await ctx.db.unsafe.insert("Request", {
      ...draft,
      status: "pending",
      requesterId: caller.userId,
      requesterName: caller.name,
      createdAt: now,
      updatedAt: now,
    });
    await ctx.db.unsafe.insert("Activity", {
      requestId: id,
      actorId: caller.userId,
      actorName: caller.name,
      kind: "created",
      createdAt: now,
    });
    return { ok: true, id: id as string } as const;
  },
});
