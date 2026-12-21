import { mutation, v } from "@pylonsync/functions";
import { requireAdmin } from "../lib/access";
import { normalizeEmail } from "../lib/team";

/**
 * Withdraw an open invite: the email can no longer create an account or
 * join. Only an admin can withdraw. A server call, so the Team page reports
 * success only after the server has deleted the invite.
 */
export default mutation<{ memberId: string }, { ok: true }>({
  auth: "user",
  args: { memberId: v.id("Member") },
  async handler(ctx, args) {
    await requireAdmin(ctx, "withdraw an invite");
    const found = await ctx.db.unsafe.get("Member", args.memberId);
    const gone = () =>
      ctx.error("NOT_FOUND", "This invite is no longer open. The person may have joined.");
    if (!found) throw gone();
    const email = normalizeEmail(String(found.email ?? ""));
    // The same lock as joinTeam: a join cannot run between the read and
    // the delete.
    await ctx.db.advisoryLock(`invite:${email}`);
    const row = await ctx.db.unsafe.get("Member", args.memberId);
    if (!row || row.userId) throw gone();
    await ctx.db.unsafe.delete("Member", args.memberId);
    // The server can return fewer rows than $limit, so stop only when a
    // query finds none.
    for (;;) {
      const invites = await ctx.db.unsafe.query("Invite", { email, $limit: 200 });
      if (invites.length === 0) break;
      for (const invite of invites) await ctx.db.unsafe.delete("Invite", invite.id as string);
    }
    return { ok: true } as const;
  },
});
