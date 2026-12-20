import { mutation, v } from "@pylonsync/functions";
import { requireAdmin } from "../lib/access";
import { nextActivityAt } from "../lib/activity";
import { LIMITS } from "../lib/requests";

/**
 * Approve or reject a pending request. Only an admin can decide. A rejection
 * needs a note that tells the requester why.
 *
 * The request lock makes two decisions on one request run one after the
 * other; the second finds the request decided and is refused.
 *
 * `seenUpdatedAt` is the `updatedAt` of the request the admin read. Each
 * edit sets a new one (see `nextUpdatedAt`), so a decision on a request that
 * changed since then is refused with CHANGED, and the admin reads the
 * request again.
 */
export default mutation<
  { requestId: string; decision: "approved" | "rejected"; note?: string; seenUpdatedAt: string | null },
  { ok: true; status: "approved" | "rejected" }
>({
  auth: "user",
  args: {
    requestId: v.id("Request"),
    decision: v.string(),
    note: v.optional(v.string()),
    seenUpdatedAt: v.union(v.string(), v.null()),
  },
  async handler(ctx, args) {
    if (args.decision !== "approved" && args.decision !== "rejected") {
      throw ctx.error("INVALID_ARGS", `Unknown decision "${args.decision}".`);
    }
    const note = args.note?.trim() || null;
    if (args.decision === "rejected" && !note) {
      throw ctx.error("INVALID_ARGS", "Enter a note that tells the requester why.");
    }
    if (note && note.length > LIMITS.note) {
      throw ctx.error("INVALID_ARGS", `Keep the note to ${LIMITS.note} characters.`);
    }

    await ctx.db.advisoryLock(`request:${args.requestId}`);
    const caller = await requireAdmin(ctx, "approve or reject a request");
    const request = await ctx.db.unsafe.get("Request", args.requestId);
    if (!request) throw ctx.error("NOT_FOUND", "This request no longer exists.");
    if (request.status !== "pending") {
      throw ctx.error("NOT_PENDING", `This request is already ${request.status}.`);
    }
    if ((request.updatedAt ?? null) !== args.seenUpdatedAt) {
      throw ctx.error("CHANGED", "The requester changed this request. Read it again, then decide.");
    }

    const now = await nextActivityAt(ctx, args.requestId);
    // Request and Activity deny client writes. The checks above are the gate.
    await ctx.db.unsafe.update("Request", args.requestId, {
      status: args.decision,
      decidedById: caller.userId,
      decidedByName: caller.name,
      decidedAt: now,
      decisionNote: note,
      updatedAt: now,
    });
    await ctx.db.unsafe.insert("Activity", {
      requestId: args.requestId,
      actorId: caller.userId,
      actorName: caller.name,
      kind: args.decision,
      text: note,
      createdAt: now,
    });
    return { ok: true, status: args.decision } as const;
  },
});
