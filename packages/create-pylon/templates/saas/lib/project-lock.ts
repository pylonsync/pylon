import type { MutationCtx } from "@pylonsync/functions";

type Ctx = Pick<MutationCtx, "db" | "error">;

/** Rows a function reads or writes in one batch. */
export const BATCH = 200;

/**
 * Lock one project for the rest of the transaction and read it again.
 *
 * createTask and deleteProject call this first, so a task cannot land in a
 * project while deleteProject removes the project and its tasks. Two calls
 * for the same project run one after the other on Postgres.
 */
export async function lockProject(ctx: Ctx, projectId: string) {
  await ctx.db.advisoryLock(`project:${projectId}`);
  const project = await ctx.db.unsafe.get("Project", projectId);
  if (!project) throw ctx.error("NOT_FOUND", "Project not found.");
  return project;
}

/**
 * Lock a workspace's project count for the rest of the transaction, then
 * check that the workspace still exists.
 *
 * createProject and setProjectStatus count the active projects before they
 * add or restore one. With this lock, two requests at the same time cannot
 * both see a count below the free plan's limit. deleteProject and
 * seedWorkspace take it too, so the count does not change between the two
 * reads in activeProjectCount. Take it before lockProject.
 *
 * _deleteWorkspaceData takes it as well. A request that waited on the lock
 * while the workspace was deleted then gets NOT_FOUND and adds no rows.
 */
export async function lockProjectCount(ctx: Ctx, orgId: string) {
  await ctx.db.advisoryLock(`org-projects:${orgId}`);
  if (!(await ctx.db.unsafe.get("Org", orgId))) {
    throw ctx.error("NOT_FOUND", "The workspace does not exist.");
  }
}

/** Active (not archived) projects in a workspace, counted in the database. */
export async function activeProjectCount(ctx: Ctx, orgId: string): Promise<number> {
  const all = await ctx.db.unsafe.count("Project", { orgId });
  const archived = await ctx.db.unsafe.count("Project", { orgId, status: "archived" });
  return all - archived;
}
