import { mutation, v } from "@pylonsync/functions";
import { parseCleanupProgress, type CleanupStepState } from "../lib/workspace-billing";

// Internal: saves that one step of a cleanup round ended
// (lib/workspace-billing.ts, runCleanup), so the next run does not repeat it.
// "clear" removes a saved state that is no longer valid. The first state of
// a round also saves when the run that made it started (`roundStartedAt`).
export default mutation<
  { id: string; key: string; state: CleanupStepState; roundStartedAt: string },
  { saved: boolean }
>({
  internal: true,
  args: { id: v.string(), key: v.string(), state: v.string(), roundStartedAt: v.string() },
  async handler(ctx, args) {
    if (args.state !== "done" && args.state !== "waiting" && args.state !== "clear") {
      throw ctx.error("INVALID_ARGUMENT", "The step state must be done, waiting or clear.");
    }
    const job = await ctx.db.unsafe.get("WorkspaceCleanup", args.id);
    if (!job) return { saved: false };
    const progress = parseCleanupProgress(job.progress);
    const empty = Object.keys(progress).length === 0;
    if (args.state === "clear") delete progress[args.key];
    else progress[args.key] = args.state;
    const roundStartedAt =
      Object.keys(progress).length === 0 ? null : empty ? args.roundStartedAt : (job.roundStartedAt ?? args.roundStartedAt);
    await ctx.db.unsafe.update("WorkspaceCleanup", args.id, { progress, roundStartedAt });
    return { saved: true };
  },
});
