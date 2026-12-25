import { mutation, v } from "@pylonsync/functions";

/**
 * Accept an outstanding invite. Takes the invite id (client resolves it by
 * looking up an OrgInvite row with the user's email). Creates the OrgMember
 * row and stamps the invite's acceptedAt.
 */
export default mutation<{ inviteId: string }, { orgId: string; alreadyMember: boolean }>({
  auth: "guest",
  args: {
    inviteId: v.id("OrgInvite"),
  },
  async handler(ctx, args) {
    if (!ctx.auth.userId) throw ctx.error("UNAUTHENTICATED", "log in first");
    // `unsafe`: the caller is not in the org yet, so its policies refuse them.
    // The checks below decide.
    const db = ctx.db.unsafe;

    const invite = await db.get("OrgInvite", args.inviteId);
    if (!invite) throw ctx.error("INVITE_NOT_FOUND", "invite does not exist");
    if ((invite as { acceptedAt?: string | null }).acceptedAt) {
      throw ctx.error("ALREADY_ACCEPTED", "this invite was already accepted");
    }

    // The invite's email must match the caller's User email — this keeps
    // a valid invite from being claimed by a different user just because
    // they saw the id somehow.
    const me = await db.get("User", ctx.auth.userId);
    const inviteEmail = (invite as { email: string }).email;
    const inviteOrgId = (invite as { orgId: string }).orgId;
    const inviteRole = (invite as { role: string }).role;
    const inviteInvitedBy = (invite as { invitedBy: string | null }).invitedBy;
    if (!me || (me as { email: string }).email.toLowerCase() !== inviteEmail.toLowerCase()) {
      throw ctx.error(
        "EMAIL_MISMATCH",
        "this invite is for a different email address",
      );
    }

    // Already a member? Just consume the invite.
    const existing = await db.query("OrgMember", {
      userId: ctx.auth.userId,
      orgId: inviteOrgId,
    });
    if (existing.length > 0) {
      await db.update("OrgInvite", args.inviteId, {
        acceptedAt: new Date().toISOString(),
      });
      return { orgId: inviteOrgId, alreadyMember: true };
    }

    // The person who sent the invite must still be allowed to invite.
    const inviters = await db.query("OrgMember", {
      userId: inviteInvitedBy,
      orgId: inviteOrgId,
    });
    const inviterRole = (inviters[0] as { role: string } | undefined)?.role;
    if (!inviteInvitedBy || (inviterRole !== "owner" && inviterRole !== "admin")) {
      throw ctx.error(
        "INVITE_WITHDRAWN",
        "the person who sent this invite can no longer invite members",
      );
    }

    const now = new Date().toISOString();
    await db.insert("OrgMember", {
      userId: ctx.auth.userId,
      orgId: inviteOrgId,
      role: inviteRole,
      invitedBy: inviteInvitedBy,
      joinedAt: now,
    });
    await db.update("OrgInvite", args.inviteId, { acceptedAt: now });

    return { orgId: inviteOrgId, alreadyMember: false };
  },
});
