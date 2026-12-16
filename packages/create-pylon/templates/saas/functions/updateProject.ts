import { mutation, v } from "@pylonsync/functions";
import { MAX_DESCRIPTION, projectDescriptionForUpdate, normalizeProjectName } from "../lib/projects";

// updateProject — the reference example for a first-party server function, and
// the core authoring loop end to end: entity → policy → FUNCTION → call it from
// the client. The project dialog (app/dashboard/projects-view.tsx) saves
// through this via `callFn("updateProject", …)`.
//
// Why a server function and not a direct client `db.update`? Two reasons the
// pattern exists:
//   1. Server-side validation the client can't be trusted to enforce — the name
//      bounds run on the server no matter what the browser sends.
//   2. Authorization beyond "owns the row". Functions BYPASS entity policies and
//      run with full DB access, so a handler that trusted a caller-supplied
//      `projectId` would be an IDOR. `ctx.requireMember` re-checks that the
//      caller belongs to THAT project's workspace, failing CLOSED (throws
//      FORBIDDEN otherwise). Pass `{ role: ["owner", "admin"] }` to make edits
//      admin-only.
//
// Archive/restore (setProjectStatus) and delete (deleteProject) are server
// functions too: the Project policy denies every direct client write.
export default mutation<
  { projectId: string; name?: string; description?: string },
  { id: string }
>({
  // `auth` defaults to "user" (secure-by-default) — requireMember does the rest.
  // The dialog sends only the fields the person changed; an omitted field
  // stays as it is, and an empty description clears it.
  args: {
    projectId: v.string(),
    name: v.optional(v.string()),
    description: v.optional(v.string()),
  },
  async handler(ctx, args) {
    let name: string | undefined;
    if (args.name !== undefined) {
      name = normalizeProjectName(args.name) ?? undefined;
      if (!name) {
        throw ctx.error("INVALID_ARGS", "Project name must be 1–80 characters.");
      }
    }
    // Load the target row, then authorize against ITS OWN workspace — never a
    // caller-supplied org id.
    const project = await ctx.db.get("Project", args.projectId);
    if (!project) {
      throw ctx.error("NOT_FOUND", "Project not found.");
    }
    await ctx.requireMember(project.orgId as string);

    const patch: { name?: string; description?: string | null } = {};
    if (name !== undefined) patch.name = name;
    if (args.description !== undefined) {
      // The length limit applies to a new description. A description saved
      // before the limit existed can stay as it is.
      const normalized = projectDescriptionForUpdate(
        args.description,
        typeof project.description === "string" ? project.description : null,
      );
      if (normalized === null) {
        throw ctx.error("INVALID_ARGS", `Project description must be ${MAX_DESCRIPTION} characters or fewer.`);
      }
      patch.description = normalized || null;
    }

    // Authorized above, so write through the explicit trusted-handler surface
    // (also correct under PYLON_STRICT_FN_POLICIES).
    if (Object.keys(patch).length > 0) await ctx.db.unsafe.update("Project", args.projectId, patch);
    return { id: args.projectId };
  },
});
