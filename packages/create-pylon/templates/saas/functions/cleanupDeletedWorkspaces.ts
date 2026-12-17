import { action } from "@pylonsync/functions";
import { runCleanup, stripeCaller, type CleanupJob } from "../lib/workspace-billing";

/** Jobs that one run checks. The next run takes the rest. */
const JOBS_PER_RUN = 20;

// Every minute (app.ts crons): checks the Stripe customers of deleted
// workspaces whose WorkspaceCleanup job is due. Each check cancels the
// subscriptions that have not ended and expires the open Checkout pages.
// lib/workspace-billing.ts (nextCleanupStep) decides when a job ends.
// Internal.
export default action<Record<string, never>, { checked: number; failed: number }>({
  internal: true,
  args: {},
  async handler(ctx) {
    await ctx.auth.elevate({ admin: true, reason: "scheduled Stripe cleanup of deleted workspaces" });
    const jobs = await ctx.runQuery<CleanupJob[]>("_dueWorkspaceCleanups", {
      now: new Date().toISOString(),
      limit: JOBS_PER_RUN,
    });
    if (jobs.length === 0) return { checked: 0, failed: 0 };
    const secretKey = ctx.env.STRIPE_SECRET_KEY;
    if (!secretKey) {
      // Each job waits longer before the next try, as after a failed Stripe call.
      const error = "STRIPE_SECRET_KEY is not set";
      console.error(`workspace cleanup: ${jobs.length} deleted workspaces wait for a Stripe check. ${error}.`);
      for (const job of jobs) await ctx.runMutation("_recordWorkspaceCleanup", { id: job.id, error });
      return { checked: 0, failed: jobs.length };
    }
    const call = stripeCaller(secretKey);
    let failed = 0;
    for (const job of jobs) {
      if (!(await runCleanup(ctx, call, job))) failed++;
    }
    return { checked: jobs.length, failed };
  },
});
