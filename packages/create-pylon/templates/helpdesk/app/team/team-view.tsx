"use client";

import { useState } from "react";
import { callFn } from "@pylonsync/react";
import { reportFailure } from "@/lib/report-failure";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { RequireAuth } from "@/components/require-auth";
import { InviteDialog, type InviteStatus } from "@/components/team/invite-dialog";
import { InvitesTable, type PendingInvite } from "@/components/team/invites-table";
import { MembersTable, type Member } from "@/components/team/members-table";
import { isOwner } from "@/lib/team";
import { Workspace, type WorkspaceData } from "../workspace";

/**
 * Who can use the app. Any member invites by email; the invited person then
 * signs up with that email and an emailed code. An owner (lib/team.ts) can
 * also remove a member, which signs them out everywhere.
 */
export function TeamView() {
  return (
    <RequireAuth>
      <Workspace pathname="/team">{(data) => <Team data={data} />}</Workspace>
    </RequireAuth>
  );
}

function Team({ data }: { data: WorkspaceData }) {
  const [tab, setTab] = useState("members");
  const me = data.agents.find((user) => user.id === data.userId);
  const iAmOwner = isOwner(me?.email);
  const nameOf = (id: string | null | undefined) => {
    const user = data.agents.find((row) => row.id === id);
    return user?.displayName || user?.email || null;
  };

  const members: Member[] = [...data.agents]
    .sort((a, b) => (a.displayName || a.email).localeCompare(b.displayName || b.email))
    .map((user) => ({
      ...user,
      role: isOwner(user.email) ? "Owner" : user.email.endsWith("@demo.invalid") ? "Demo" : "Member",
      isYou: user.id === data.userId,
      removable: iAmOwner && user.id !== data.userId && !isOwner(user.email),
    }));
  const invites: PendingInvite[] = [...data.invites]
    .sort((a, b) => (b.createdAt ?? "").localeCompare(a.createdAt ?? ""))
    .map((invite) => ({ ...invite, invitedByName: nameOf(invite.invitedBy) }));

  async function invite(email: string): Promise<InviteStatus> {
    const { status } = await callFn<{ status: InviteStatus }>("inviteTeammate", { email });
    if (status === "invited") {
      toast("Invite added", { description: `${email.trim().toLowerCase()} can now sign up.` });
      setTab("invited");
    }
    return status;
  }

  const inviteButton = <InviteDialog onInvite={invite} />;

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
              Invited <span className="tabular text-xs text-muted-foreground">{invites.length}</span>
            </TabsTrigger>
          </TabsList>
        </div>
        <TabsContent value="members" className="flex min-h-0 flex-col">
          <MembersTable
            members={members}
            onRemove={async (member) => {
              try {
                await callFn("removeTeammate", { userId: member.id });
                toast("Member removed", { description: member.email });
              } catch (err) {
                toast("Could not remove the member", {
                  description: err instanceof Error ? err.message : undefined,
                });
                throw err;
              }
            }}
          />
        </TabsContent>
        <TabsContent value="invited" className="flex min-h-0 flex-col">
          <InvitesTable
            invites={invites}
            action={inviteButton}
            onWithdraw={(row) =>
              reportFailure("The invite was not withdrawn", async () => {
                await callFn("withdrawInvite", { inviteId: row.id });
                toast("Invite withdrawn", { description: row.email });
              })
            }
          />
        </TabsContent>
      </Tabs>
    </>
  );
}
