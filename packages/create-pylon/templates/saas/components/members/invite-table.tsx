import { useState, type ReactNode } from "react";
import { MailPlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { EmptyState } from "@/components/empty-state";
import { formatDate } from "@/lib/format";
import { roleLabel } from "@/lib/workspace";

export interface InviteRow {
  id: string;
  email: string;
  role: string;
  /** ISO timestamp. */
  expiresAt: string;
}

/** Invites that nobody accepted yet. Revoke cancels the link. */
export function InviteTable({
  invites,
  onRevoke,
  action,
}: {
  invites: InviteRow[];
  /** Rejects when the server refuses; the row stays. */
  onRevoke: (invite: InviteRow) => Promise<void>;
  /** Shown in the empty state, such as the invite button. */
  action?: ReactNode;
}) {
  const columns: ColumnDef<InviteRow>[] = [
    {
      key: "email",
      header: "Email",
      cell: (row) => (
        <span className="block truncate font-medium" title={row.email}>
          {row.email}
        </span>
      ),
    },
    {
      key: "role",
      header: "Role",
      hideBelow: "sm",
      className: "w-24",
      cell: (row) => <span className="text-muted-foreground">{roleLabel(row.role)}</span>,
    },
    {
      key: "expires",
      header: "Expires",
      hideBelow: "md",
      className: "w-32",
      cell: (row) => <span className="text-muted-foreground">{formatDate(row.expiresAt)}</span>,
    },
    {
      key: "actions",
      header: "",
      className: "w-24 text-right",
      cell: (row) => <RevokeButton onRevoke={() => onRevoke(row)} />,
    },
  ];
  return (
    <DataTable
      rows={invites}
      columns={columns}
      label="Pending invites"
      empty={
        <EmptyState
          icon={<MailPlus />}
          title="No pending invites"
          description="An invite shows here until the person joins."
          action={action}
        />
      }
    />
  );
}

function RevokeButton({ onRevoke }: { onRevoke: () => Promise<void> }) {
  const [pending, setPending] = useState(false);
  return (
    <Button
      size="sm"
      variant="ghost"
      disabled={pending}
      onClick={async () => {
        setPending(true);
        try {
          await onRevoke();
        } catch {
          // The row stays. The caller shows the error.
        } finally {
          setPending(false);
        }
      }}
    >
      {pending ? "Revoking…" : "Revoke"}
    </Button>
  );
}
