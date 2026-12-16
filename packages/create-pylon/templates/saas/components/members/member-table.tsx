import { Badge } from "@/components/ui/badge";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { PersonAvatar } from "@/components/person-avatar";
import { roleLabel } from "@/lib/workspace";
import { MemberActions } from "./member-actions";

export interface MemberRow {
  /** The member's user id. */
  id: string;
  name: string;
  email: string | null;
  role: string;
  /** The signed-in person. */
  isYou: boolean;
  /** The signed-in person may change this member's role or remove them. */
  manageable: boolean;
}

/** Everyone in the workspace, with a row menu for owners and admins. */
export function MemberTable({
  members,
  loading,
  loadingRows,
  onRoleChange,
  onRemove,
}: {
  members: MemberRow[];
  loading?: boolean;
  loadingRows?: number;
  onRoleChange: (member: MemberRow, role: string) => void;
  onRemove: (member: MemberRow) => void;
}) {
  const columns: ColumnDef<MemberRow>[] = [
    {
      key: "name",
      header: "Member",
      cell: (row) => (
        <span className="flex min-w-0 items-center gap-2.5">
          <PersonAvatar name={row.name} />
          <span className="min-w-0">
            <span className="flex min-w-0 items-center gap-1.5">
              <span className="truncate font-medium" title={row.name}>
                {row.name}
              </span>
              {row.isYou ? <span className="shrink-0 text-muted-foreground">(you)</span> : null}
            </span>
            {row.email && row.email !== row.name ? (
              <span className="block truncate text-xs text-muted-foreground" title={row.email}>
                {row.email}
              </span>
            ) : null}
          </span>
        </span>
      ),
    },
    {
      key: "role",
      header: "Role",
      className: "w-24",
      cell: (row) => <Badge variant="outline">{roleLabel(row.role)}</Badge>,
    },
    {
      key: "actions",
      header: "",
      className: "w-14 text-right",
      cell: (row) =>
        row.manageable ? (
          <MemberActions
            name={row.name}
            role={row.role}
            onRoleChange={(role) => onRoleChange(row, role)}
            onRemove={() => onRemove(row)}
          />
        ) : null,
    },
  ];
  return <DataTable rows={members} columns={columns} loading={loading} loadingRows={loadingRows} label="Members" />;
}
