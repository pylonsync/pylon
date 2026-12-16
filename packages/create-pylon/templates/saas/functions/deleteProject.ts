import { mutation, v } from "@pylonsync/functions";
import { BATCH, lockProject } from "../lib/project-lock";

// deleteProject: removes a project and every task in it. The caller must be
// a member of the project's own workspace.
export default mutation<{ projectId: string }, { ok: true; tasks: number }>({
  args: { projectId: v.string() },
  async handler(ctx, args) {
    // createTask takes the same lock, so no task lands in the project
    // between the reads below and its deletion.
    const project = await lockProject(ctx, args.projectId);
    await ctx.requireMember(String(project.orgId));

    // The Project and Task policies deny client writes; the membership check
    // above is the gate. A query without $limit stops at the default limit,
    // so delete the tasks in batches.
    let tasks = 0;
    for (;;) {
      const rows = await ctx.db.unsafe.query("Task", { projectId: args.projectId, $limit: BATCH });
      for (const t of rows) await ctx.db.unsafe.delete("Task", String(t.id));
      tasks += rows.length;
      if (rows.length < BATCH) break;
    }
    await ctx.db.unsafe.delete("Project", args.projectId);
    return { ok: true, tasks };
  },
});
