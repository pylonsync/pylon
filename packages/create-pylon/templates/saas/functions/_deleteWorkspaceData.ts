import { mutation, v } from "@pylonsync/functions";
import { ACTIVE_STATUSES } from "../lib/plans";
import { BATCH, lockProject, lockProjectCount } from "../lib/project-lock";

// Internal: the database half of deleteWorkspace. In one transaction it
// deletes the workspace's tasks, projects, invites, memberships,
// subscription rows and the Org row.
//
// `stripeChecked` is true when deleteWorkspace read the subscriptions from
// Stripe and canceled them. When Stripe is not configured, the local
// subscription rows are the only record, and a renewing one blocks the
// delete.
export default mutation<
  { orgId: string; stripeChecked: boolean },
  { ok: true; projects: number; tasks: number }
>({
  internal: true,
  args: { orgId: v.string(), stripeChecked: v.boolean() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });

    // createProject, setProjectStatus, seedWorkspace and deleteProject take
    // this lock and then check that the Org exists, so none of them adds a
    // project to a deleted workspace.
    await lockProjectCount(ctx, args.orgId);

    if (!args.stripeChecked) {
      // Page by id: the server can return fewer rows than $limit, and a
      // renewing row can be after many canceled ones.
      for (let after = ""; ; ) {
        const subs = (await ctx.db.unsafe.query("StripeSubscription", {
          referenceId: args.orgId,
          ...(after ? { id: { $gt: after } } : {}),
          $order: { id: "asc" },
          $limit: BATCH,
        })) as Array<{ id: string; status?: string; cancelAtPeriodEnd?: boolean }>;
        if (subs.length === 0) break;
        if (subs.some((s) => ACTIVE_STATUSES.includes(s.status ?? "") && !s.cancelAtPeriodEnd)) {
          throw ctx.error("SUBSCRIPTION_ACTIVE", "Cancel the subscription on the Billing page first.");
        }
        after = String(subs[subs.length - 1].id);
      }
    }

    // Every entity below denies client deletes; the owner check above is
    // the gate. Deleted rows stop matching, so each read returns the next
    // batch, and only an empty read ends a loop.
    const deleteAll = async (entity: string, filter: Record<string, unknown>) => {
      let count = 0;
      for (;;) {
        const rows = await ctx.db.unsafe.query(entity, { ...filter, $limit: BATCH });
        if (rows.length === 0) return count;
        for (const row of rows) await ctx.db.unsafe.delete(entity, String(row.id));
        count += rows.length;
      }
    };

    // createTask takes only the project lock. Take it for each project
    // before deleting the project's tasks, so a task cannot be added after
    // the tasks are gone and before the project is.
    let projects = 0;
    let tasks = 0;
    for (;;) {
      const rows = await ctx.db.unsafe.query("Project", { orgId: args.orgId, $limit: BATCH });
      if (rows.length === 0) break;
      for (const row of rows) {
        const projectId = String(row.id);
        await lockProject(ctx, projectId);
        tasks += await deleteAll("Task", { projectId });
        await ctx.db.unsafe.delete("Project", projectId);
        projects++;
      }
    }
    // A task whose project row is gone still has the orgId.
    tasks += await deleteAll("Task", { orgId: args.orgId });
    await deleteAll("OrgInvite", { orgId: args.orgId });
    await deleteAll("OrgMember", { orgId: args.orgId });
    await deleteAll("StripeSubscription", { referenceId: args.orgId });
    await ctx.db.unsafe.delete("Org", args.orgId);
    return { ok: true, projects, tasks };
  },
});
