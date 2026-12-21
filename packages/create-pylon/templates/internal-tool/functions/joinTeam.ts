import { mutation } from "@pylonsync/functions";
import { memberRow } from "../lib/access";
import { isEmail, normalizeEmail, roleWithoutInvite, type Role } from "../lib/team";

/**
 * Put the signed-in account on the team, once. The app calls it after every
 * sign-in; it does nothing for someone who is already a member.
 *
 * An account joins when its verified email has an open invite (a Member row
 * with no `userId`), is in OWNERS (as an admin), or is at a domain in
 * TEAM_DOMAINS (as a member). Anyone else stays outside: the policies show
 * them no rows, and the app shows "You are not on this team".
 */
/**
 * The caller's own email comes back so the "not on this team" screen can name
 * it. `joined` is true when this call put the caller on the team: rows they
 * could not read before are now theirs to read, and the app fetches them.
 */
interface JoinResult {
  member: boolean;
  role: Role | null;
  email: string;
  joined: boolean;
}

export default mutation<Record<string, never>, JoinResult>({
  auth: "user",
  args: {},
  async handler(ctx) {
    // The caller may not be a member yet, so the policies hide their own
    // User row from them. The server-trust reads below are the check.
    const user = await ctx.db.unsafe.get("User", ctx.auth.userId);
    const email = normalizeEmail(String(user?.email ?? ""));
    const outside: JoinResult = { member: false, role: null, email, joined: false };

    const already = await memberRow(ctx, ctx.auth.userId);
    if (already) return { member: true, role: already.role as Role, email, joined: false };

    // Only a proven email may take an invite. An account made before
    // sign-up was limited may hold an email it never proved.
    if (!user || !user.emailVerified || !isEmail(email)) return outside;

    // The same lock as inviteTeammate and withdrawInvite, so an invite and
    // its withdrawal cannot cross a join.
    await ctx.db.advisoryLock(`invite:${email}`);
    const again = await memberRow(ctx, ctx.auth.userId);
    if (again) return { member: true, role: again.role as Role, email, joined: false };

    const now = new Date().toISOString();
    const [row] = await ctx.db.unsafe.query("Member", { email, $limit: 1 });
    if (row) {
      // A row linked to another account that still exists stays with it.
      // A row whose account was deleted passes to the new account.
      if (row.userId && (await ctx.db.unsafe.get("User", row.userId as string))) {
        return outside;
      }
      await ctx.db.unsafe.update("Member", row.id as string, { userId: ctx.auth.userId, joinedAt: now });
      return { member: true, role: row.role as Role, email, joined: true };
    }

    const role = roleWithoutInvite(email);
    if (!role) return outside;
    await ctx.db.unsafe.insert("Member", { email, userId: ctx.auth.userId, role, invitedAt: now, joinedAt: now });
    return { member: true, role, email, joined: true };
  },
});
