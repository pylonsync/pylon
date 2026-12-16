import { mutation, v } from "@pylonsync/functions";
import { isOwner, normalizeEmail } from "../lib/team";

const BATCH = 200;

/**
 * Remove a member: delete their User row and any invite for their email.
 * Only an owner (lib/team.ts) can do this, and not to themselves.
 *
 * Deleting the User row ends every session the person has, on every server,
 * so they are signed out at once. The movements they recorded stay, with the
 * name stored on each movement.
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
    const email = normalizeEmail(String(target.email ?? ""));
    // The Invite and User policies deny client deletes, so these use the
    // server-trust surface. The owner checks above are the gate.
    // Delete in batches. The server can return fewer rows than $limit, so
    // stop only when a query finds none.
    for (;;) {
      const invites = await ctx.db.query("Invite", { email, $limit: BATCH });
      if (invites.length === 0) break;
      for (const invite of invites) await ctx.db.unsafe.delete("Invite", invite.id as string);
    }
    await ctx.db.unsafe.delete("User", args.userId);
    return { ok: true } as const;
  },
});
