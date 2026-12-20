// The membership and role checks every server function starts with.
//
// The policies in app.ts already hide every row from a signed-in account
// that is not on the team. Functions check again because they write with
// `ctx.db.unsafe`, which skips the policies.

import type { MutationCtx } from "@pylonsync/functions";
import type { Role } from "./team";

export type Ctx = MutationCtx<"required">;

export interface Caller {
  userId: string;
  /** The name to store on rows the caller writes: display name, else email. */
  name: string;
  email: string;
  role: Role;
  memberId: string;
}

/** The Member row of a user, or null. Reads past the policies. */
export async function memberRow(ctx: Ctx, userId: string): Promise<Record<string, unknown> | null> {
  const [row] = await ctx.db.unsafe.query("Member", { userId, $limit: 1 });
  return row ?? null;
}

/** The name stored on a row: the display name, else the email. */
export function personName(user: Record<string, unknown> | null | undefined): string {
  return String(user?.displayName || user?.email || "Someone");
}

/** The caller, when they are on the team. Throws FORBIDDEN otherwise. */
export async function requireMember(ctx: Ctx): Promise<Caller> {
  const member = await memberRow(ctx, ctx.auth.userId);
  if (!member) throw ctx.error("FORBIDDEN", "You are not on this team.");
  const user = await ctx.db.unsafe.get("User", ctx.auth.userId);
  return {
    userId: ctx.auth.userId,
    name: personName(user),
    email: String(user?.email ?? ""),
    role: member.role === "admin" ? "admin" : "member",
    memberId: member.id as string,
  };
}

/** The caller, when they are an admin. Throws FORBIDDEN otherwise. */
export async function requireAdmin(ctx: Ctx, action: string): Promise<Caller> {
  const caller = await requireMember(ctx);
  if (caller.role !== "admin") throw ctx.error("FORBIDDEN", `Only an admin can ${action}.`);
  return caller;
}

/**
 * The lock that role changes and removals take. With it, two admins who
 * demote each other at once run one after the other, and the second sees
 * that the first left one admin.
 */
export const ROLES_LOCK = "team:roles";

/**
 * The lock every write of the Settings row takes. With it, two first writes
 * (a rename and the seed, say) cannot both find no row and insert two.
 */
export const SETTINGS_LOCK = "settings";

/** The number of admins on the team. Run it under ROLES_LOCK. */
export async function adminCount(ctx: Ctx): Promise<number> {
  return ctx.db.unsafe.count("Member", { role: "admin" });
}
