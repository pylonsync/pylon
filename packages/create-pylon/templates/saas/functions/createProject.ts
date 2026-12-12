import { mutation, v } from "@pylonsync/functions";
import { MAX_DESCRIPTION, normalizeProjectDescription, normalizeProjectName } from "../lib/projects";
import { canCreateProject, planFromSubscriptions } from "../lib/plans";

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

    const subs = (await ctx.db.unsafe.query("StripeSubscription", {
      referenceId: args.orgId,
    })) as Array<{ plan?: string; status?: string }>;
    const plan = planFromSubscriptions(subs);

    const projects = (await ctx.db.unsafe.query("Project", { orgId: args.orgId })) as Array<{
      status?: string;
    }>;
    const active = projects.filter((p) => (p.status ?? "active") !== "archived").length;
    if (!canCreateProject(plan, active)) {
      throw ctx.error(
        "LIMIT_REACHED",
        "This workspace is at the free plan's project limit. Upgrade to Pro for unlimited projects.",
      );
    }

    const id = (await ctx.db.unsafe.insert("Project", {
      orgId: args.orgId,
      name,
      status: "active",
      ...(description ? { description } : {}),
    })) as string;
    return { id };
  },
});
