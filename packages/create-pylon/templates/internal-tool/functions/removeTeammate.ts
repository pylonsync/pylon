import { mutation, v } from "@pylonsync/functions";
import { ROLES_LOCK, adminCount, memberRow, requireAdmin } from "../lib/access";
import { isOwner, normalizeEmail } from "../lib/team";

/**
 * Remove a member: delete their Member row, their User row, and any invite
 * for their email. Only an admin can do this, and not to themselves.
 *
 * Deleting the User row ends every session the person has, on every server,
 * so they are signed out at once. Their requests and comments stay, with the
 * name stored on each one.
 */
export default mutation<{ userId: string }, { ok: true }>({
  auth: "user",
  args: { userId: v.id("User") },
  async handler(ctx, args) {
    // The roles lock first, then the role check: an admin demoted a moment
    // ago cannot remove anyone.
    await ctx.db.advisoryLock(ROLES_LOCK);
    await requireAdmin(ctx, "remove a teammate");
    if (args.userId === ctx.auth.userId) {
      throw ctx.error("INVALID_ARGS", "You cannot remove yourself.");
    }
    const target = await ctx.db.unsafe.get("User", args.userId);
    if (!target) throw ctx.error("NOT_FOUND", "This person is no longer on the team.");
    if (isOwner(target.email as string)) {
      throw ctx.error(
        "FORBIDDEN",
        "Owners are listed in lib/team.ts. Remove the email there to remove an owner.",
      );
    }
    const member = await memberRow(ctx, args.userId);
    if (member?.role === "admin" && (await adminCount(ctx)) <= 1) {
      throw ctx.error("LAST_ADMIN", "The team needs one admin. Make another person an admin first.");
    }
    // Member, Invite and User deny client deletes, so these use the
    // server-trust surface. The admin checks above are the gate.
    const email = normalizeEmail(String(target.email ?? ""));
    // The server can return fewer rows than $limit, so each loop stops
    // only when a query finds none.
    for (const [entity, filter] of [
      ["Member", { userId: args.userId }],
      ["Member", { email }],
      ["Invite", { email }],
    ] as const) {
      for (;;) {
        const rows = await ctx.db.unsafe.query(entity, { ...filter, $limit: 200 });
        if (rows.length === 0) break;
        for (const row of rows) await ctx.db.unsafe.delete(entity, row.id as string);
      }
    }
    await ctx.db.unsafe.delete("User", args.userId);
    return { ok: true } as const;
  },
});
