import { mutation, v } from "@pylonsync/functions";
import { BATCH, lockProject, lockProjectCount } from "../lib/project-lock";

// deleteProject: removes a project and every task in it. The caller must be
// a member of the project's own workspace.
export default mutation<{ projectId: string }, { ok: true; tasks: number }>({
  args: { projectId: v.string() },
  async handler(ctx, args) {
    const found = await ctx.db.unsafe.get("Project", args.projectId);
    if (!found) throw ctx.error("NOT_FOUND", "Project not found.");
    await ctx.requireMember(String(found.orgId));
    // The count lock first, in the same order as setProjectStatus: the
    // project count does not change while createProject or setProjectStatus
    // counts. The project lock keeps createTask from adding a task to the
    // project between the reads below and its deletion.
    await lockProjectCount(ctx, String(found.orgId));
    await lockProject(ctx, args.projectId);

    // The Project and Task policies deny client writes; the membership check
    // above is the gate. Deleted rows stop matching, so each read returns
    // the next batch. The server can return fewer rows than $limit while
    // more match, so only an empty read ends the loop.
    let tasks = 0;
    for (;;) {
      const rows = await ctx.db.unsafe.query("Task", { projectId: args.projectId, $limit: BATCH });
      if (rows.length === 0) break;
      for (const t of rows) await ctx.db.unsafe.delete("Task", String(t.id));
      tasks += rows.length;
    }
    await ctx.db.unsafe.delete("Project", args.projectId);
    return { ok: true, tasks };
  },
});
