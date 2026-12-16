import { mutation, v } from "@pylonsync/functions";
import { isEmail, normalizeEmail } from "../lib/team";

/**
 * Let an email create an account. Any member can invite.
 *
 * Sign-up compares the lowercase email with the Invite table, so the email is
 * stored in that form. The invited person signs in with that email and proves
 * they own it with an emailed code; nothing else about the invite is secret.
 */
export default mutation<{ email: string }, { ok: true; id: string | null; status: "invited" | "member" | "pending" }>({
  auth: "user",
  args: { email: v.string() },
  async handler(ctx, args) {
    const email = normalizeEmail(args.email);
    if (!isEmail(email)) {
      throw ctx.error("INVALID_EMAIL", "Enter an email address, such as sam@company.com.");
    }
    // Two members can invite the same address at once. On Postgres both
    // would pass the checks below and the unique email index would refuse
    // one, so the checks and the insert run one invite at a time per email.
    await ctx.db.advisoryLock(`invite:${email}`);
    if ((await ctx.db.query("User", { email, $limit: 1 })).length > 0) {
      return { ok: true, id: null, status: "member" } as const;
    }
    const pending = await ctx.db.query("Invite", { email, $limit: 1 });
    if (pending.length > 0) {
      return { ok: true, id: pending[0].id as string, status: "pending" } as const;
    }
    // The Invite policy denies client writes, so the insert uses the
    // server-trust surface. The checks above are the gate.
    const id = await ctx.db.unsafe.insert("Invite", {
      email,
      invitedBy: ctx.auth.userId,
      createdAt: new Date().toISOString(),
    });
    return { ok: true, id: id as string, status: "invited" } as const;
  },
});
