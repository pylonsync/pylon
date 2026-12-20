"use client";

import { useState } from "react";
import { callFn } from "@pylonsync/react";
import { reportFailure } from "@/lib/report-failure";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { toast } from "@/components/ui/toast";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { PageHeader } from "@/components/page-header";
import { RequireAuth } from "@/components/require-auth";
import { InviteDialog, type InviteStatus } from "@/components/team/invite-dialog";
import { InvitesTable } from "@/components/team/invites-table";
import { MembersTable, type MemberListRow } from "@/components/team/members-table";
import { ROLES, isOwner, type Role } from "@/lib/team";
import { Workspace, type WorkspaceData } from "../workspace";

/**
 * Who is on the team. An admin invites by email; the invited person signs up
 * with that email and an emailed code. An admin also changes roles and
 * removes people. The server functions check each of these again.
 */
export function TeamView() {
  return (
    <RequireAuth>
      <Workspace pathname="/team">{(data) => <Team data={data} />}</Workspace>
    </RequireAuth>
  );
}

/** The person a confirm dialog is about. */
interface Target {
  userId: string;
  name: string;
  email: string;
}

function Team({ data }: { data: WorkspaceData }) {
  const [tab, setTab] = useState("members");
  // The confirm dialogs hold the person they are about (the id, with the
  // name to show), not a boolean, so a sync that changes or removes the row
  // does not change or close them.
  const [roleChange, setRoleChange] = useState<(Target & { role: Role }) | null>(null);
  const [removing, setRemoving] = useState<Target | null>(null);

  const admins = data.team.filter((m) => m.role === "admin").length;
  const members: MemberListRow[] = data.team.map((m) => ({
    id: m.userId,
    email: m.email,
    name: m.name,
    role: m.role,
    joinedAt: m.joinedAt,
    isYou: m.userId === data.me.userId,
    // The server refuses to demote the last admin, and to make an account
    // without a verified email an admin. The menu mirrors both. While an
    // account's record is not loaded (`verified` is null), the server checks.
    canChangeRole:
      data.isAdmin &&
      !(m.role === "admin" && admins <= 1) &&
      (m.role === "admin" || m.verified !== false),
    canRemove:
      data.isAdmin &&
      m.userId !== data.me.userId &&
      !isOwner(m.email) &&
      !(m.role === "admin" && admins <= 1),
  }));
  const target = (m: MemberListRow): Target => ({ userId: m.id, name: m.name, email: m.email });

  async function invite(email: string): Promise<InviteStatus> {
    const { status } = await callFn<{ status: InviteStatus }>("inviteTeammate", { email });
    if (status === "invited") {
      toast("Invite added", { description: `${email.trim().toLowerCase()} can now sign up.` });
      setTab("invited");
    }
    return status;
  }

  const inviteButton = data.isAdmin ? <InviteDialog onInvite={invite} /> : null;
  const roleName = (role: Role) => ROLES.find((r) => r.id === role)?.label.toLowerCase() ?? role;

  return (
    <>
      <PageHeader title="Team" count={data.navCounts["/team"]}>
        {inviteButton}
      </PageHeader>
      <Tabs
        value={tab}
        onValueChange={(next) => typeof next === "string" && setTab(next)}
        className="min-h-0 flex-1 gap-0"
      >
        <div className="flex h-11 shrink-0 items-center border-b px-3 md:px-5">
          <TabsList variant="line" aria-label="Team">
            <TabsTrigger value="members">
              Members <span className="tabular text-xs text-muted-foreground">{members.length}</span>
            </TabsTrigger>
            <TabsTrigger value="invited">
              Invited <span className="tabular text-xs text-muted-foreground">{data.invites.length}</span>
            </TabsTrigger>
          </TabsList>
        </div>
        <TabsContent value="members" className="flex min-h-0 flex-col">
          <MembersTable
            members={members}
            showActions={data.isAdmin}
            onChangeRole={(member, role) => setRoleChange({ ...target(member), role })}
            onRemove={(member) => setRemoving(target(member))}
          />
        </TabsContent>
        <TabsContent value="invited" className="flex min-h-0 flex-col">
          <InvitesTable
            invites={data.invites}
            action={inviteButton}
            onWithdraw={
              data.isAdmin
                ? (row) =>
                    reportFailure("The invite was not withdrawn", async () => {
                      await callFn("withdrawInvite", { memberId: row.id });
                      toast("Invite withdrawn", { description: row.email });
                    })
                : undefined
            }
          />
        </TabsContent>
      </Tabs>

      <ConfirmDialog
        open={roleChange !== null}
        title={
          roleChange
            ? `Make ${roleChange.name} ${roleChange.role === "admin" ? "an" : "a"} ${roleName(roleChange.role)}?`
            : ""
        }
        description={
          roleChange?.role === "admin"
            ? "An admin decides requests, invites and removes people, and changes roles."
            : "A member files requests and comments. A member cannot decide requests or invite people."
        }
        confirmLabel={roleChange?.role === "admin" ? "Make admin" : "Make member"}
        pendingLabel="Saving…"
        onOpenChange={(next) => {
          if (!next) setRoleChange(null);
        }}
        onConfirm={async () => {
          if (!roleChange) return;
          const { userId, name, role } = roleChange;
          await callFn("setRole", { userId, role });
          toast("Role changed", { description: `${name} is now ${roleName(role)}.` });
          setRoleChange((current) => (current?.userId === userId ? null : current));
        }}
      />
      <ConfirmDialog
        open={removing !== null}
        destructive
        title={removing ? `Remove ${removing.name}?` : ""}
        description="This deletes their account and signs them out on every device. Their requests and comments stay. To let them back in, invite them again."
        confirmLabel="Remove"
        pendingLabel="Removing…"
        onOpenChange={(next) => {
          if (!next) setRemoving(null);
        }}
        onConfirm={async () => {
          if (!removing) return;
          const { userId, email } = removing;
          await callFn("removeTeammate", { userId });
          toast("Member removed", { description: email });
          setRemoving((current) => (current?.userId === userId ? null : current));
        }}
      />
    </>
  );
}
