"use client";

import { useState } from "react";
import { Card } from "@/components/ui/card";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format";
import { MEMBER_SKELETON_ROWS } from "@/lib/workspace";
import { InviteDialog } from "./invite-dialog";
import { InviteTable, type InviteRow } from "./invite-table";
import { MemberTable, type MemberRow } from "./member-table";

/**
 * The Members page: the roster and, for owners and admins, the pending
 * invites in a second tab. It renders from props;
 * `app/dashboard/members-view.tsx` loads the lists and runs the writes.
 */
export function MembersPage({
  members,
  invites,
  memberCount,
  canManage,
  onInvite,
  onRoleChange,
  onRemove,
  onRevoke,
}: {
  /** null while the roster loads. */
  members: MemberRow[] | null;
  /** null while the invites load, or for a plain member. */
  invites: InviteRow[] | null;
  /** Members in the server render, so the placeholder rows match the roster. */
  memberCount: number;
  canManage: boolean;
  onInvite: (email: string) => Promise<void>;
  onRoleChange: (member: MemberRow, role: string) => void;
  /** Rejects when the remove failed; the dialog stays open. */
  onRemove: (member: MemberRow) => Promise<void>;
  /** Rejects when the server refuses; the row stays. */
  onRevoke: (invite: InviteRow) => Promise<void>;
}) {
  const [tab, setTab] = useState("members");
  const [removing, setRemoving] = useState<MemberRow | null>(null);
  const [removeOpen, setRemoveOpen] = useState(false);
  // The server render reads at most MEMBER_SKELETON_ROWS + 1 rows, so a
  // larger count is not the real total. Show no count until the roster loads.
  const shownCount = members?.length ?? (memberCount > MEMBER_SKELETON_ROWS ? null : memberCount);

  return (
    <div className="mx-auto max-w-3xl">
      <Tabs value={tab} onValueChange={(value) => setTab(String(value))}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <TabsList aria-label="Members and invites">
            <TabsTrigger value="members" className="px-3">
              Members
              {shownCount !== null ? (
                <span className="font-mono text-[11px] tabular-nums text-muted-foreground">{formatCount(shownCount)}</span>
              ) : null}
            </TabsTrigger>
            {canManage ? (
              <TabsTrigger value="invites" className="px-3">
                Invited
                {invites ? (
                  <span className="font-mono text-[11px] tabular-nums text-muted-foreground">
                    {formatCount(invites.length)}
                  </span>
                ) : null}
              </TabsTrigger>
            ) : null}
          </TabsList>
          {canManage ? <InviteDialog onInvite={onInvite} /> : null}
        </div>

        <TabsContent value="members" className="mt-5">
          <Card className="gap-0 py-0">
            <MemberTable
              members={members ?? []}
              loading={members === null}
              loadingRows={Math.max(1, Math.min(memberCount, MEMBER_SKELETON_ROWS))}
              onRoleChange={onRoleChange}
              onRemove={(m) => {
                setRemoving(m);
                setRemoveOpen(true);
              }}
            />
          </Card>
          {!canManage ? (
            <p className="mt-3 text-xs text-muted-foreground">Only owners and admins can invite people.</p>
          ) : null}
        </TabsContent>

        {canManage ? (
          <TabsContent value="invites" className="mt-5">
            <Card className="gap-0 py-0">
              <InviteTable invites={invites ?? []} onRevoke={onRevoke} />
            </Card>
          </TabsContent>
        ) : null}
      </Tabs>

      <ConfirmDialog
        open={removeOpen}
        onOpenChange={setRemoveOpen}
        title={`Remove ${removing?.name ?? "this member"}?`}
        description="They lose access to this workspace and its projects. To let them back in, invite them again."
        confirmLabel="Remove"
        pendingLabel="Removing…"
        onConfirm={() => (removing ? onRemove(removing) : Promise.resolve())}
      />
    </div>
  );
}
