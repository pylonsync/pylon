import { mutation, v } from "@pylonsync/functions";
import { ROLES_LOCK, adminCount, memberRow, requireAdmin } from "../lib/access";
import { isRole, type Role } from "../lib/team";

/**
 * Make a member an admin, or an admin a member. Only an admin can change a
 * role. The team always keeps one admin: the server refuses to demote the
 * last one, the caller included.
 *
 * Only an account with a verified email can become an admin. A demo
 * teammate (lib/demo-team.ts) has none and cannot sign in, so an admin role
 * on it would leave the team with an admin nobody can use.
 */
export default mutation<{ userId: string; role: Role }, { ok: true; role: Role }>({
  auth: "user",
  args: { userId: v.id("User"), role: v.string() },
  async handler(ctx, args) {
    if (!isRole(args.role)) throw ctx.error("INVALID_ARGS", `Unknown role "${args.role}".`);
    // One role change at a time, so two admins who demote each other at
    // once cannot leave the team with none. The role check runs under the
    // lock: an admin demoted a moment ago cannot change roles.
    await ctx.db.advisoryLock(ROLES_LOCK);
    await requireAdmin(ctx, "change a role");
    const member = await memberRow(ctx, args.userId);
    if (!member) throw ctx.error("NOT_FOUND", "This person is no longer on the team.");
    if (member.role === args.role) return { ok: true, role: args.role } as const;
    if (args.role === "admin") {
      const user = await ctx.db.unsafe.get("User", args.userId);
      if (!user?.emailVerified) {
        throw ctx.error(
          "UNVERIFIED",
          "This account has no verified email. Only an account with a verified email can be an admin.",
        );
      }
    }
    if (member.role === "admin" && (await adminCount(ctx)) <= 1) {
      throw ctx.error("LAST_ADMIN", "The team needs one admin. Make another person an admin first.");
    }
    // Member denies client writes. The admin check above is the gate.
    await ctx.db.unsafe.update("Member", member.id as string, { role: args.role });
    return { ok: true, role: args.role } as const;
  },
});
