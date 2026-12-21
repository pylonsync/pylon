import { DataTable, type ColumnDef } from "@/components/data-table";
import { PersonAvatar } from "@/components/person-avatar";
import { formatDate } from "@/lib/format";
import { ROLES, type Role } from "@/lib/team";
import { MemberActions } from "./member-actions";

export interface MemberListRow {
  /** The user id. */
  id: string;
  email: string;
  name: string;
  role: Role;
  joinedAt: string | null;
  /** The signed-in person. */
  isYou: boolean;
  /** The signed-in admin may change this role. False for the last admin. */
  canChangeRole: boolean;
  /** The signed-in admin may remove this person. */
  canRemove: boolean;
}

const roleLabel = (role: Role) => ROLES.find((r) => r.id === role)?.label ?? role;

/** Everyone on the team. An admin sees a menu on each row. */
export function MembersTable({
  members,
  showActions,
  onChangeRole,
  onRemove,
}: {
  members: MemberListRow[];
  /** True for an admin. */
  showActions: boolean;
  onChangeRole: (member: MemberListRow, role: Role) => void;
  onRemove: (member: MemberListRow) => void;
}) {
  const columns: ColumnDef<MemberListRow>[] = [
    {
      key: "name",
      header: "Member",
      cell: (row) => (
        <span className="flex min-w-0 items-center gap-2.5">
          <PersonAvatar name={row.name} size="sm" />
          <span className="min-w-0">
            <span className="block truncate font-medium">
              {row.name}
              {row.isYou ? <span className="font-normal text-muted-foreground"> (you)</span> : null}
            </span>
            <span className="block truncate text-xs text-muted-foreground">{row.email}</span>
          </span>
        </span>
      ),
    },
    {
      key: "role",
      header: "Role",
      className: "w-24",
      cell: (row) => <span className="text-muted-foreground">{roleLabel(row.role)}</span>,
    },
    {
      key: "joined",
      header: "Joined",
      hideBelow: "md",
      className: "w-32",
      cell: (row) => <span className="text-muted-foreground">{formatDate(row.joinedAt)}</span>,
    },
  ];
  if (showActions) {
    columns.push({
      key: "actions",
      header: "",
      className: "w-14 text-right",
      cell: (row) =>
        row.canChangeRole || row.canRemove ? (
          <MemberActions
            name={row.name}
            role={row.role}
            canChangeRole={row.canChangeRole}
            canRemove={row.canRemove}
            onChangeRole={(role) => onChangeRole(row, role)}
            onRemove={() => onRemove(row)}
          />
        ) : null,
    });
  }
  return <DataTable rows={members} columns={columns} label="Members" />;
}
