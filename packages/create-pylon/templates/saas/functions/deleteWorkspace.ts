import { mutation, v } from "@pylonsync/functions";
import { ACTIVE_STATUSES } from "../lib/plans";
import { BATCH, lockProjectCount } from "../lib/project-lock";

// deleteWorkspace: deletes a workspace and everything in it, in one
// transaction: its tasks, projects, invites, memberships, and the Org row.
// Owners only. The framework's DELETE /api/auth/orgs/:id removes only the
// Org, its memberships, and its invites, so the settings page calls this
// function instead.
//
// A subscription that still renews blocks the delete: the person cancels
// it on the Billing page first, so Stripe does not charge for a workspace
// that no longer exists.
export default mutation<{ orgId: string }, { ok: true; projects: number; tasks: number }>({
  args: { orgId: v.string() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });

    const subs = (await ctx.db.unsafe.query("StripeSubscription", {
      referenceId: args.orgId,
    })) as Array<{ status?: string; cancelAtPeriodEnd?: boolean }>;
    if (subs.some((s) => ACTIVE_STATUSES.includes(s.status ?? "") && !s.cancelAtPeriodEnd)) {
      throw ctx.error("SUBSCRIPTION_ACTIVE", "Cancel the subscription on the Billing page first.");
    }

    // createProject, setProjectStatus, seedWorkspace and deleteProject take
    // this lock, so no project is added while the workspace is deleted.
    await lockProjectCount(ctx, args.orgId);

    // Every entity below denies client deletes; the owner check above is
    // the gate. Deleted rows stop matching, so each read returns the next
    // batch, and only an empty read ends a loop (the server can return
    // fewer rows than $limit while more match).
    const deleteAll = async (entity: string) => {
      let count = 0;
      for (;;) {
        const rows = await ctx.db.unsafe.query(entity, { orgId: args.orgId, $limit: BATCH });
        if (rows.length === 0) return count;
        for (const row of rows) await ctx.db.unsafe.delete(entity, String(row.id));
        count += rows.length;
      }
    };
    const tasks = await deleteAll("Task");
    const projects = await deleteAll("Project");
    await deleteAll("OrgInvite");
    await deleteAll("OrgMember");
    await ctx.db.unsafe.delete("Org", args.orgId);
    return { ok: true, projects, tasks };
  },
});
