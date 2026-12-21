import { mutation, v } from "@pylonsync/functions";
import { requireAdmin } from "../lib/access";
import { isEmail, normalizeEmail } from "../lib/team";

/**
 * Invite an email to the team. Only an admin can invite.
 *
 * It adds a Member row with no `userId` (the open invite) and, when the email
 * has no account yet, an Invite row that lets it sign up. Sign-up compares
 * the lowercase email with the Invite table, so both store that form. The
 * person signs in with that email and proves they own it with an emailed
 * code; nothing else about the invite is secret.
 */
export default mutation<{ email: string }, { ok: true; id: string | null; status: "invited" | "member" | "pending" }>({
  auth: "user",
  args: { email: v.string() },
  async handler(ctx, args) {
    const caller = await requireAdmin(ctx, "invite people");
    const email = normalizeEmail(args.email);
    if (!isEmail(email)) {
      throw ctx.error("INVALID_EMAIL", "Enter an email address, such as sam@company.com.");
    }
    // Two admins can invite the same address at once. On Postgres both
    // would pass the checks below and the unique email index would refuse
    // one, so the checks and the insert run one invite at a time per email.
    await ctx.db.advisoryLock(`invite:${email}`);
    const [member] = await ctx.db.unsafe.query("Member", { email, $limit: 1 });
    if (member) {
      return { ok: true, id: member.id as string, status: member.userId ? "member" : "pending" } as const;
    }
    const now = new Date().toISOString();
    // Member and Invite deny client writes, so the inserts use the
    // server-trust surface. The admin check and the checks above are the gate.
    const id = await ctx.db.unsafe.insert("Member", {
      email,
      role: "member",
      invitedBy: caller.userId,
      invitedAt: now,
    });
    const hasAccount = (await ctx.db.unsafe.query("User", { email, $limit: 1 })).length > 0;
    const hasInvite = (await ctx.db.unsafe.query("Invite", { email, $limit: 1 })).length > 0;
    if (!hasAccount && !hasInvite) {
      await ctx.db.unsafe.insert("Invite", { email, invitedBy: caller.userId, createdAt: now });
    }
    return { ok: true, id: id as string, status: "invited" } as const;
  },
});
