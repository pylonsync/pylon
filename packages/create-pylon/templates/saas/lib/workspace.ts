// Row shapes the dashboard reads for the active workspace, and the role
// rules the UI shows. The server checks every role again; these only decide
// which controls to show.

/** An `Org` row: the workspace. */
export interface OrgInfo {
  id: string;
  name: string;
  createdAt: string;
}

/** The signed-in person's `User` row. */
export interface AccountInfo {
  id: string;
  email: string;
  displayName?: string | null;
}

/**
 * An `OrgMember` row as `serverData.list("OrgMember")` returns it. The read
 * policy returns the caller's memberships in every workspace plus everyone
 * in the active one, so filter by `orgId` to count one workspace.
 */
export interface OrgMemberRow {
  id: string;
  orgId: string;
  userId: string;
  role: string;
}

/** A `StripeSubscription` row, scoped to the active workspace by `referenceId`. */
export interface Subscription {
  id: string;
  referenceId: string;
  plan: string;
  status: string;
  /** The Stripe subscription id. The Billing page sends it with cancel, resume and manage. */
  stripeSubscriptionId?: string;
  cancelAtPeriodEnd?: boolean;
  currentPeriodEnd?: string;
  /** True for a yearly price. Missing on rows the webhook wrote before it stored the interval. */
  annual?: boolean | null;
}

/** Workspace roles a person can have. Only an owner can delete the workspace. */
export const ROLES = ["owner", "admin", "member"] as const;

/** Roles an owner or admin can give to another member. */
export const ASSIGNABLE_ROLES = ["admin", "member"] as const;

export const ROLE_LABEL: Record<string, string> = {
  owner: "Owner",
  admin: "Admin",
  member: "Member",
};

/** Owners and admins manage members, billing, and the workspace name. */
export function isManager(role: string): boolean {
  return role === "owner" || role === "admin";
}

/** A role's label, or the raw role with a capital letter. */
export function roleLabel(role: string): string {
  return ROLE_LABEL[role] ?? role.charAt(0).toUpperCase() + role.slice(1);
}

/** Subscription statuses that give the workspace the paid plan. */
export const ACTIVE_SUBSCRIPTION = ["active", "trialing", "past_due"];

/** True when the subscription is usable. */
export function isActiveSubscription(sub: Subscription | null | undefined): sub is Subscription {
  return !!sub && ACTIVE_SUBSCRIPTION.includes(sub.status);
}

/**
 * The subscriptions the Billing page shows for the workspace: each usable
 * one, the ones that renew first. A workspace can have two (two first
 * Checkouts at the same time), and the owner must be able to cancel each.
 * With no usable one, the latest row, or none.
 */
export function billingSubscriptions(subs: Subscription[], tenantId: string): Subscription[] {
  const own = subs.filter((s) => s.referenceId === tenantId);
  const usable = own.filter((s) => isActiveSubscription(s));
  if (usable.length > 0) {
    return [...usable].sort((a, b) => Number(!!a.cancelAtPeriodEnd) - Number(!!b.cancelAtPeriodEnd));
  }
  return own.length > 0 ? [own[0]] : [];
}

const STATUS_LABEL: Record<string, string> = {
  active: "Active",
  trialing: "Trial",
  past_due: "Payment due",
  canceled: "Canceled",
};

/** A subscription status as the Billing page shows it. */
export function subscriptionStatusLabel(status: string): string {
  return STATUS_LABEL[status] ?? status;
}

/** Placeholder rows at most on the Members page while the roster loads. */
export const MEMBER_SKELETON_ROWS = 20;

/**
 * Creates a workspace and switches the session to it. It rejects only when
 * the create fails. When the switch fails, the workspace exists, so it
 * resolves with `openError`: the caller must not offer a second create.
 */
export async function createAndOpenWorkspace(
  name: string,
  api: {
    createOrg: (name: string) => Promise<{ id: string }>;
    selectOrg: (id: string) => Promise<unknown>;
  },
): Promise<{ id: string; openError: unknown | null }> {
  const org = await api.createOrg(name);
  try {
    await api.selectOrg(org.id);
    return { id: org.id, openError: null };
  } catch (err) {
    return { id: org.id, openError: err };
  }
}
