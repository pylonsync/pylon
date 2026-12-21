import { mutation, v } from "@pylonsync/functions";
import { lockAssignments } from "../lib/assignment";
import { isOwner, normalizeEmail } from "../lib/team";

/**
 * Remove a member: delete their User row and any invite for their email.
 * Only an owner (lib/team.ts) can do this, and not to themselves.
 *
 * Deleting the User row ends every session the person has, on every server,
 * so they are signed out at once. Their messages stay. Their tickets go back
 * to the queue as unassigned, so the Unassigned filter finds them.
 */
export default mutation<{ userId: string }, { ok: true }>({
  auth: "user",
  args: { userId: v.id("User") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!isOwner(me?.email as string | undefined)) {
      throw ctx.error("FORBIDDEN", "Only an owner can remove a teammate.");
    }
    if (args.userId === ctx.auth.userId) {
      throw ctx.error("INVALID_ARGS", "You cannot remove yourself.");
    }
    const target = await ctx.db.get("User", args.userId);
    if (!target) return { ok: true } as const;
    if (isOwner(target.email as string)) {
      throw ctx.error(
        "FORBIDDEN",
        "Owners are listed in lib/team.ts. Remove the email there to remove an owner.",
      );
    }
    // The Invite and User policies deny client deletes, so these use the
    // server-trust surface. The owner checks above are the gate.
    const email = normalizeEmail(String(target.email ?? ""));
    for (const invite of await ctx.db.query("Invite", { email, $limit: 1 })) {
      await ctx.db.unsafe.delete("Invite", invite.id as string);
    }
    // Under the lock no ticket is assigned to this teammate, or moved away
    // from them, until the transaction ends.
    await lockAssignments(ctx);
    const now = new Date().toISOString();
    // An unassigned ticket stops matching, so each read returns the next
    // batch. The server can return fewer rows than $limit, so only an empty
    // read ends.
    for (;;) {
      const tickets = await ctx.db.query("Ticket", { assigneeId: args.userId, $limit: 200 });
      if (tickets.length === 0) break;
      for (const ticket of tickets) {
        await ctx.db.update("Ticket", ticket.id as string, { assigneeId: null, updatedAt: now });
      }
    }
    await ctx.db.unsafe.delete("User", args.userId);
    return { ok: true } as const;
  },
});
