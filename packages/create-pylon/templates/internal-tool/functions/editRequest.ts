import { mutation, v } from "@pylonsync/functions";
import { requireMember } from "../lib/access";
import { draftProblem, nextUpdatedAt, type RequestDraft } from "../lib/requests";

const FIELDS = ["title", "details", "amountCents", "category"] as const;

/**
 * Change your own pending request. The form sends only the fields the person
 * changed, and this writes only those. A decided request does not change: the
 * decision was made on what it said.
 */
export default mutation<
  { requestId: string; title?: string; details?: string | null; amountCents?: number | null; category?: string },
  { ok: true; changed: number }
>({
  auth: "user",
  args: {
    requestId: v.id("Request"),
    title: v.optional(v.string()),
    details: v.optional(v.union(v.string(), v.null())),
    amountCents: v.optional(v.union(v.number(), v.null())),
    category: v.optional(v.string()),
  },
  async handler(ctx, args) {
    const caller = await requireMember(ctx);
    const input = args as Record<string, unknown>;
    const changes: Partial<RequestDraft> = {};
    for (const key of FIELDS) {
      if (!(key in input) || input[key] === undefined) continue;
      const value = input[key];
      if (key === "title") changes.title = String(value).trim();
      else if (key === "details") changes.details = value === null ? null : String(value).trim() || null;
      else if (key === "amountCents") changes.amountCents = value === null ? null : (value as number);
      else changes.category = value as RequestDraft["category"];
    }
    const problem = draftProblem(changes);
    if (problem) throw ctx.error("INVALID_ARGS", problem);

    // The same lock as decideRequest: an edit and a decision run one after
    // the other, so a request is never decided on text that then changes.
    await ctx.db.advisoryLock(`request:${args.requestId}`);
    const request = await ctx.db.unsafe.get("Request", args.requestId);
    if (!request) throw ctx.error("NOT_FOUND", "This request no longer exists.");
    if (request.requesterId !== caller.userId) {
      throw ctx.error("FORBIDDEN", "Only the person who filed a request can change it.");
    }
    if (request.status !== "pending") {
      throw ctx.error("NOT_PENDING", "This request is already decided. File a new one.");
    }
    const count = Object.keys(changes).length;
    if (count === 0) return { ok: true, changed: 0 } as const;

    const now = new Date();
    // Under the lock, so each edit gets an `updatedAt` no other edit has.
    // It can be later than `now`, so the activity uses `now`: the request's
    // history is sorted by `createdAt`, and the other activities use the
    // clock.
    const revision = nextUpdatedAt(request.updatedAt as string | null | undefined, now);
    // Request and Activity deny client writes. The checks above are the gate.
    await ctx.db.unsafe.update("Request", args.requestId, { ...changes, updatedAt: revision });
    await ctx.db.unsafe.insert("Activity", {
      requestId: args.requestId,
      actorId: caller.userId,
      actorName: caller.name,
      kind: "edited",
      createdAt: now.toISOString(),
    });
    return { ok: true, changed: count } as const;
  },
});
