"use client";

import { useEffect, useState } from "react";
import {
  createInvite,
  listInvites,
  listOrgMembers,
  removeMember,
  revokeInvite,
  updateMemberRole,
  type OrgMember,
  type PendingInvite,
} from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import type { InviteRow } from "@/components/members/invite-table";
import type { MemberRow } from "@/components/members/member-table";
import { MembersPage } from "@/components/members/members-page";
import { reportFailure } from "@/lib/report-failure";
import { unixToIso } from "@/lib/format";
import { personName } from "@/lib/names";
import { isManager } from "@/lib/workspace";

/**
 * The Members page with its data. The roster comes from the framework's
 * members endpoint, which joins each member's email and name on the server
 * (the User read policy blocks reading other people through sync). Invites
 * and role changes are limited to owners and admins here and on the server.
 */
export function MembersView({
  orgId,
  memberCount,
  currentUserId,
  role,
}: {
  orgId: string;
  memberCount: number;
  currentUserId: string;
  role: string;
}) {
  const canManage = isManager(role);
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [invites, setInvites] = useState<PendingInvite[] | null>(null);

  async function load() {
    const roster = await listOrgMembers(orgId);
    setMembers(roster);
    // The invites endpoint answers 403 to a plain member, so only managers
    // ask. It also returns accepted invites, so drop any whose email already
    // belongs to a member.
    if (canManage) {
      const joined = new Set(roster.map((m) => (m.email ?? "").toLowerCase()));
      const list = await listInvites(orgId);
      setInvites(list.filter((i) => !joined.has(i.email.toLowerCase())));
    }
  }
  // Reload the roster and the invites. A failure shows a toast.
  function reload() {
    void reportFailure("The members did not load", load).catch(() => {});
  }
  useEffect(() => {
    reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [orgId]);

  async function invite(email: string) {
    try {
      await createInvite(orgId, email, "member");
    } catch {
      throw new Error("The invite was not sent. Check the address.");
    }
    toast.success("Invite sent", { description: email });
    reload();
  }

  async function changeRole(member: MemberRow, next: string) {
    if (next === member.role) return;
    try {
      await reportFailure("The role did not change", () => updateMemberRole(orgId, member.id, next));
      toast(`${member.name} is now ${next === "admin" ? "an admin" : "a member"}`);
    } catch {
      // reportFailure showed the error.
    } finally {
      reload();
    }
  }

  async function remove(member: MemberRow) {
    await reportFailure("The member was not removed", () => removeMember(orgId, member.id));
    setMembers((prev) => prev?.filter((m) => m.user_id !== member.id) ?? null);
    toast(`${member.name} removed`);
    reload();
  }

  async function revoke(row: InviteRow) {
    await reportFailure("The invite was not revoked", () => revokeInvite(orgId, row.id));
    setInvites((prev) => prev?.filter((i) => i.id !== row.id) ?? null);
    toast("Invite revoked", { description: row.email });
  }

  const memberRows: MemberRow[] | null =
    members?.map((m) => {
      const isYou = m.user_id === currentUserId;
      return {
        id: m.user_id,
        name: personName({ name: m.name, email: m.email }) || "Unknown member",
        email: m.email,
        role: m.role,
        isYou,
        manageable: canManage && !isYou && m.role !== "owner",
      };
    }) ?? null;
  const inviteRows: InviteRow[] | null =
    invites?.map((i) => ({ id: i.id, email: i.email, role: i.role, expiresAt: unixToIso(i.expires_at) })) ?? null;

  return (
    <MembersPage
      members={memberRows}
      invites={inviteRows}
      memberCount={memberCount}
      canManage={canManage}
      onInvite={invite}
      onRoleChange={(m, r) => void changeRole(m, r)}
      onRemove={remove}
      onRevoke={revoke}
    />
  );
}
