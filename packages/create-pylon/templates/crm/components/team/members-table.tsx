import { DataTable, type ColumnDef } from "@/components/data-table";
import { PersonAvatar } from "@/components/person-avatar";
import { relativeTime } from "@/lib/pipeline";
import { MemberActions } from "./member-actions";

export interface Member {
  id: string;
  email: string;
  displayName?: string | null;
  createdAt?: string | null;
  role: "Owner" | "Member" | "Demo";
  /** The signed-in person. */
  isYou: boolean;
  /** The signed-in person may remove this member. */
  removable: boolean;
}

/** Everyone with an account. An owner can remove a member from the row menu. */
export function MembersTable({
  members,
  onRemove,
}: {
  members: Member[];
  onRemove: (member: Member) => Promise<void>;
}) {
  const columns: ColumnDef<Member>[] = [
    {
      key: "name",
      header: "Member",
      cell: (row) => {
        const name = row.displayName || row.email;
        return (
          <span className="flex min-w-0 items-center gap-2.5">
            <PersonAvatar name={name} size="sm" />
            <span className="min-w-0">
              <span className="block truncate font-medium">
                {name}
                {row.isYou ? <span className="font-normal text-muted-foreground"> (you)</span> : null}
              </span>
              <span className="block truncate text-xs text-muted-foreground">{row.email}</span>
            </span>
          </span>
        );
      },
    },
    {
      key: "role",
      header: "Role",
      hideBelow: "sm",
      className: "w-28",
      cell: (row) => <span className="text-muted-foreground">{row.role}</span>,
    },
    {
      key: "joined",
      header: "Joined",
      hideBelow: "md",
      className: "w-28",
      cell: (row) => <span className="text-muted-foreground">{relativeTime(row.createdAt)}</span>,
    },
    {
      key: "actions",
      header: "",
      className: "w-14 text-right",
      cell: (row) =>
        row.removable ? (
          <MemberActions name={row.displayName || row.email} onRemove={() => onRemove(row)} />
        ) : null,
    },
  ];
  return <DataTable rows={members} columns={columns} label="Members" />;
}
