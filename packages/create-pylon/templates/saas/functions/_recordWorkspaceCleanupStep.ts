import { mutation, v } from "@pylonsync/functions";
import { parseCleanupProgress } from "../lib/workspace-billing";

// Internal: saves that one step of a cleanup round ended
// (lib/workspace-billing.ts, runCleanup), so the next run does not repeat it.
export default mutation<{ id: string; key: string; state: "done" | "waiting" }, { saved: boolean }>({
  internal: true,
  args: { id: v.string(), key: v.string(), state: v.string() },
  async handler(ctx, args) {
    if (args.state !== "done" && args.state !== "waiting") {
      throw ctx.error("INVALID_ARGUMENT", "The step state must be done or waiting.");
    }
    const job = await ctx.db.unsafe.get("WorkspaceCleanup", args.id);
    if (!job) return { saved: false };
    const progress = parseCleanupProgress(job.progress);
    progress[args.key] = args.state;
    await ctx.db.unsafe.update("WorkspaceCleanup", args.id, { progress });
    return { saved: true };
  },
});
