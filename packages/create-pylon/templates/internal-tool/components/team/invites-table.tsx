import { useState, type ReactNode } from "react";
import { MailPlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { EmptyState } from "@/components/empty-state";
import { relativeTime } from "@/lib/format";

export interface PendingInvite {
  /** The Member row id. */
  id: string;
  email: string;
  invitedByName: string | null;
  invitedAt: string | null;
}

/**
 * Invites that nobody has used yet. An admin can withdraw one; a member
 * sees the list without the button.
 */
export function InvitesTable({
  invites,
  onWithdraw,
  action,
}: {
  invites: PendingInvite[];
  /** Rejects when the server refuses; the row stays. Omit for a member. */
  onWithdraw?: (invite: PendingInvite) => Promise<void>;
  /** Shown in the empty state, such as the invite button. */
  action?: ReactNode;
}) {
  const columns: ColumnDef<PendingInvite>[] = [
    {
      key: "email",
      header: "Email",
      cell: (row) => <span className="block truncate font-medium">{row.email}</span>,
    },
    {
      key: "by",
      header: "Invited by",
      hideBelow: "sm",
      cell: (row) => <span className="text-muted-foreground">{row.invitedByName ?? "—"}</span>,
    },
    {
      key: "when",
      header: "Sent",
      hideBelow: "md",
      className: "w-28",
      cell: (row) => <span className="text-muted-foreground">{relativeTime(row.invitedAt)}</span>,
    },
  ];
  if (onWithdraw) {
    columns.push({
      key: "actions",
      header: "",
      className: "w-28 text-right",
      cell: (row) => <WithdrawButton onWithdraw={() => onWithdraw(row)} />,
    });
  }
  return (
    <DataTable
      rows={invites}
      columns={columns}
      label="Invited"
      empty={
        <EmptyState
          icon={<MailPlus />}
          title="No open invites"
          description="An invite stays here until the person signs in for the first time."
          action={action}
        />
      }
    />
  );
}

function WithdrawButton({ onWithdraw }: { onWithdraw: () => Promise<void> }) {
  const [pending, setPending] = useState(false);
  return (
    <Button
      size="sm"
      variant="ghost"
      disabled={pending}
      onClick={async () => {
        setPending(true);
        try {
          await onWithdraw();
        } catch {
          // The row stays. The caller shows the error.
        } finally {
          setPending(false);
        }
      }}
    >
      {pending ? "Withdrawing…" : "Withdraw"}
    </Button>
  );
}
