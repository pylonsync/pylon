import { mutation, v } from "@pylonsync/functions";
import { SETTINGS_LOCK, requireAdmin } from "../lib/access";
import { LIMITS } from "../lib/requests";

/** Rename the workspace. Only an admin can. There is one Settings row. */
export default mutation<{ workspaceName: string }, { ok: true }>({
  auth: "user",
  args: { workspaceName: v.string() },
  async handler(ctx, args) {
    const caller = await requireAdmin(ctx, "change the settings");
    const workspaceName = args.workspaceName.trim();
    if (!workspaceName) throw ctx.error("INVALID_ARGS", "Enter a workspace name.");
    if (workspaceName.length > LIMITS.workspaceName) {
      throw ctx.error("INVALID_ARGS", `Keep the name to ${LIMITS.workspaceName} characters.`);
    }
    // One writer at a time, so two first saves cannot make two rows.
    await ctx.db.advisoryLock(SETTINGS_LOCK);
    const now = new Date().toISOString();
    const [row] = await ctx.db.unsafe.query("Settings", { $limit: 1 });
    // Settings denies client writes. The admin check is the gate.
    if (row) {
      await ctx.db.unsafe.update("Settings", row.id as string, { workspaceName, updatedById: caller.userId, updatedAt: now });
    } else {
      await ctx.db.unsafe.insert("Settings", { workspaceName, updatedById: caller.userId, updatedAt: now });
    }
    return { ok: true } as const;
  },
});
