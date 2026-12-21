import { mutation, v } from "@pylonsync/functions";
import { MAX_DESCRIPTION, normalizeProjectDescription, normalizeProjectName } from "../lib/projects";
import { canCreateProject, planFromSubscriptions } from "../lib/plans";
import { activeProjectCount, lockProjectCount } from "../lib/project-lock";

// createProject — the free-tier cap lives here, on the server. The Project
// policy denies client inserts, so a browser cannot skip the paywall by
// writing the row itself. Returns LIMIT_REACHED when the workspace is at the
// cap; the Projects tab opens the upgrade dialog on that code.
export default mutation<
  { orgId: string; name: string; description?: string },
  { id: string }
>({
  args: {
    orgId: v.string(),
    name: v.string(),
    description: v.optional(v.string()),
  },
  async handler(ctx, args) {
    const name = normalizeProjectName(args.name);
    if (!name) {
      throw ctx.error("INVALID_ARGS", "Project name must be 1–80 characters.");
    }
    const description = normalizeProjectDescription(args.description);
    if (description === null) {
      throw ctx.error("INVALID_ARGS", `Project description must be ${MAX_DESCRIPTION} characters or fewer.`);
    }
    // Any member of the workspace may create a project. Fails closed.
    await ctx.requireMember(args.orgId);

    await lockProjectCount(ctx, args.orgId);
    const subs = (await ctx.db.unsafe.query("StripeSubscription", {
      referenceId: args.orgId,
    })) as Array<{ plan?: string; status?: string }>;
    const plan = planFromSubscriptions(subs);

    if (!canCreateProject(plan, await activeProjectCount(ctx, args.orgId))) {
      throw ctx.error(
        "LIMIT_REACHED",
        "This workspace is at the free plan's project limit. Upgrade to Pro for unlimited projects.",
      );
    }

    // The Project policy denies client writes; the membership check and the
    // limit check above are the gate.
    const id = (await ctx.db.unsafe.insert("Project", {
      orgId: args.orgId,
      name,
      status: "active",
      ...(description ? { description } : {}),
    })) as string;
    return { id };
  },
});
