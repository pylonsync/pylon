import { mutation, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import { touchQueue } from "../lib/queue-signal";

// rejectSubmission — owner-only. Marks a submission rejected (it never becomes
// a public Listing). Kept (not deleted) so the owner has a record; a real app
// might purge rejected rows on a schedule.
export default mutation<{ submissionId: string }, { ok: boolean }>({
  auth: "user",
  args: { submissionId: v.id("Submission") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can moderate submissions.");
    }
    // approve and reject share this lock, so a submission is decided once.
    await ctx.db.advisoryLock(`submission:${args.submissionId}`);
    // The owner check above is the gate. The policy denies client reads.
    const sub = (await ctx.db.unsafe.get("Submission", args.submissionId)) as { status: string } | null;
    if (!sub) throw ctx.error("NOT_FOUND", "Submission not found.");
    if (sub.status === "rejected") return { ok: true }; // idempotent
    if (sub.status === "approved") throw ctx.error("CONFLICT", "This submission is approved. Its listing is in the directory.");
    await ctx.db.unsafe.update("Submission", args.submissionId, { status: "rejected" });
    await touchQueue(ctx.db.unsafe);
    return { ok: true };
  },
});
