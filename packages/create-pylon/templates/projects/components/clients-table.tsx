import type { ReactNode } from "react";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { PersonAvatar } from "@/components/person-avatar";
import { duration, money } from "@/lib/work";

export interface ClientSummary {
  id: string;
  name: string;
  email?: string | null;
  projectCount: number;
  loggedMinutes: number;
  billableCents: number;
}

/** Clients with their project count, logged time and billable value. */
export function ClientsTable({
  clients,
  loading,
  empty,
  actions,
}: {
  clients: ClientSummary[];
  loading?: boolean;
  empty: ReactNode;
  actions: (client: ClientSummary) => ReactNode;
}) {
  const columns: ColumnDef<ClientSummary>[] = [
    {
      key: "name",
      header: "Client",
      className: "w-[55%] md:w-[30%]",
      cell: (row) => (
        <span className="flex min-w-0 items-center gap-2.5">
          <PersonAvatar name={row.name} shape="square" />
          <span className="min-w-0">
            <span className="block truncate font-medium">{row.name}</span>
            <span className="block truncate text-xs text-muted-foreground md:hidden">
              {row.email ?? ""}
            </span>
          </span>
        </span>
      ),
    },
    {
      key: "email",
      header: "Email",
      hideBelow: "md",
      cell: (row) =>
        row.email ? (
          <a
            href={`mailto:${row.email}`}
            className="text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
          >
            {row.email}
          </a>
        ) : (
          <span className="text-muted-foreground">—</span>
        ),
    },
    {
      key: "projects",
      header: "Projects",
      hideBelow: "sm",
      className: "w-24",
      numeric: true,
      cell: (row) => row.projectCount,
    },
    {
      key: "logged",
      header: "Logged",
      hideBelow: "lg",
      className: "w-28",
      numeric: true,
      cell: (row) => duration(row.loggedMinutes),
    },
    {
      key: "billable",
      header: "Billable",
      className: "w-28 md:w-36",
      numeric: true,
      cell: (row) => money(row.billableCents),
    },
    {
      key: "actions",
      header: "",
      className: "w-14 text-right",
      cell: (row) => actions(row),
    },
  ];

  return <DataTable rows={clients} columns={columns} loading={loading} label="Clients" empty={empty} />;
}
