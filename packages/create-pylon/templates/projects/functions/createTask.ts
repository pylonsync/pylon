import { mutation, v } from "@pylonsync/functions";
import { isValidTaskStatus } from "../lib/work";
import { nextPosition } from "../lib/task-position";

/**
 * Add a task to the end of a column.
 *
 * The server sets the position under the project's lock, so two people who
 * add a task to one column at once get different positions. The Task policy
 * denies client inserts, so this is the only way to add a task.
 */
export default mutation<
  { projectId: string; title: string; status: string; assigneeId: string | null; estimateMinutes: number },
  { ok: true; id: string }
>({
  auth: "user",
  args: {
    projectId: v.id("Project"),
    title: v.string(),
    status: v.string(),
    assigneeId: v.optional(v.union(v.id("User"), v.null())),
    estimateMinutes: v.number(),
  },
  async handler(ctx, args) {
    const title = args.title.trim();
    if (title === "") throw ctx.error("INVALID_ARGS", "Enter a title.");
    if (!isValidTaskStatus(args.status)) {
      throw ctx.error("INVALID_ARGS", `Unknown status "${args.status}".`);
    }
    const estimateMinutes = Math.trunc(Number(args.estimateMinutes) || 0);
    if (estimateMinutes < 0) throw ctx.error("INVALID_ARGS", "The estimate cannot be negative.");

    await ctx.db.advisoryLock(`project:${args.projectId}`);
    const project = await ctx.db.get("Project", args.projectId);
    if (!project) throw ctx.error("NOT_FOUND", "Project not found.");
    if (args.assigneeId && !(await ctx.db.get("User", args.assigneeId))) {
      throw ctx.error("NOT_FOUND", "The assignee is not on the team.");
    }

    const now = new Date().toISOString();
    const id = await ctx.db.unsafe.insert("Task", {
      projectId: args.projectId,
      title,
      status: args.status,
      assigneeId: args.assigneeId || null,
      estimateMinutes,
      position: await nextPosition(ctx.db, args.projectId, args.status),
      createdAt: now,
      updatedAt: now,
    });
    return { ok: true, id: id as string } as const;
  },
});
