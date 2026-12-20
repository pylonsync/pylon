import { mutation, v } from "@pylonsync/functions";
import { ACTIVE_STATUSES } from "../lib/plans";
import { BATCH, lockProject, lockProjectCount } from "../lib/project-lock";
import { lockBilling, recordedCustomerIds, workspaceCustomerIds } from "../lib/workspace-billing";

// Internal: the database half of deleteWorkspace. In one transaction it
// deletes the workspace's tasks, projects, invites, memberships,
// subscription rows and the Org row.
//
// `checkedCustomerIds` holds the Stripe customers whose subscriptions
// deleteWorkspace read from Stripe. If the workspace has a customer that is
// not in the list, the delete fails with BILLING_CHANGED. When the
// workspace has a Stripe customer, the same transaction adds a
// WorkspaceCleanup row: the cleanup job then cancels the customers'
// subscriptions and expires their Checkout pages, also after a restart.
//
// `checkedAt` is when deleteWorkspace started, before its Stripe check. The
// cleanup job voids the unpaid invoices and refunds the paid ones of the
// subscriptions that Stripe created at or after it: they started from a
// Checkout page that was open during the delete.
//
// Without `checkedCustomerIds` (STRIPE_SECRET_KEY is not set), the local
// subscription rows are the only record, and a renewing one blocks the
// delete. The cleanup job is still added, and it waits until the key is
// set.
export default mutation<
  { orgId: string; checkedCustomerIds?: string[]; checkedAt?: string },
  { ok: true; projects: number; tasks: number; cleanupId: string | null }
>({
  internal: true,
  args: {
    orgId: v.string(),
    checkedCustomerIds: v.optional(v.array(v.string())),
    checkedAt: v.optional(v.string()),
  },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });

    // createProject, setProjectStatus, seedWorkspace and deleteProject take
    // this lock and then check that the Org exists, so none of them adds a
    // project to a deleted workspace.
    await lockProjectCount(ctx, args.orgId);
    // _pylonStripeSetCustomerId takes this lock, so no customer is added
    // after the read below.
    await lockBilling(ctx, args.orgId);
    const customerIds = await workspaceCustomerIds(ctx, args.orgId);

    if (args.checkedCustomerIds) {
      const checked = new Set(args.checkedCustomerIds);
      if (customerIds.some((id) => !checked.has(id))) {
        throw ctx.error("BILLING_CHANGED", "The billing of the workspace changed. Try again.");
      }
    } else {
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

    // The cleanup job reads the customers from OrgStripeCustomer, so record
    // the ones that are only on the Org row or a subscription row.
    let cleanupId: string | null = null;
    if (customerIds.length > 0) {
      const recorded = new Set(await recordedCustomerIds(ctx, args.orgId));
      const now = new Date().toISOString();
      for (const customerId of customerIds) {
        if (recorded.has(customerId)) continue;
        await ctx.db.unsafe.insert("OrgStripeCustomer", { orgId: args.orgId, customerId, createdAt: now });
      }
      cleanupId = String(
        await ctx.db.unsafe.insert("WorkspaceCleanup", {
          orgId: args.orgId,
          deletedAt: now,
          refundSince: args.checkedAt ?? now,
          nextAttemptAt: now,
          attempts: 0,
        }),
      );
    }

    await ctx.db.unsafe.delete("Org", args.orgId);
    return { ok: true, projects, tasks, cleanupId };
  },
});
