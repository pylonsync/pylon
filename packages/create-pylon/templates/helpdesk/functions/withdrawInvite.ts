import { mutation, v } from "@pylonsync/functions";

/**
 * Withdraw an invite: the email can no longer create an account. Any member
 * can withdraw. A server call, so the Team page reports success only after
 * the server has deleted the invite.
 */
export default mutation<{ inviteId: string }, { ok: true }>({
  auth: "user",
  args: { inviteId: v.id("Invite") },
  async handler(ctx, args) {
    // The Invite policy denies client deletes, so this uses the server-trust
    // surface. A signed-in user is a team member: sign-up is invite-only.
    const deleted = await ctx.db.unsafe.delete("Invite", args.inviteId);
    if (!deleted) {
      throw ctx.error(
        "NOT_FOUND",
        "This invite is no longer open. The person may have created an account.",
      );
    }
    return { ok: true } as const;
  },
});
