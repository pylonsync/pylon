import type { ReactNode } from "react";
import { Inbox } from "lucide-react";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { EmptyState } from "@/components/empty-state";
import { relativeTime } from "@/lib/format";
import { categoryLabel, formatAmount, type RequestRow } from "@/lib/requests";
import { RequestList } from "./request-list";
import { StatusLabel } from "./status-label";

/**
 * The requests on this page. A table from the `md` breakpoint up; on a phone,
 * a list of rows. Both open a request with `onOpen`.
 */
export function RequestsTable({
  rows,
  loading,
  emptyTitle,
  emptyDescription,
  emptyAction,
  onOpen,
}: {
  rows: RequestRow[];
  loading?: boolean;
  emptyTitle: string;
  emptyDescription: string;
  emptyAction?: ReactNode;
  onOpen: (row: RequestRow) => void;
}) {
  const columns: ColumnDef<RequestRow>[] = [
    {
      key: "title",
      header: "Request",
      cell: (row) => <span className="block truncate font-medium">{row.title}</span>,
    },
    {
      key: "requester",
      header: "Requester",
      className: "w-40",
      cell: (row) => <span className="block truncate text-muted-foreground">{row.requesterName}</span>,
    },
    {
      key: "category",
      header: "Category",
      hideBelow: "lg",
      className: "w-28",
      cell: (row) => <span className="text-muted-foreground">{categoryLabel(row.category)}</span>,
    },
    {
      key: "amount",
      header: "Amount",
      numeric: true,
      className: "w-32",
      cell: (row) => formatAmount(row.amountCents) || <span className="text-muted-foreground">None</span>,
    },
    {
      key: "status",
      header: "Status",
      className: "w-32",
      cell: (row) => <StatusLabel status={row.status} />,
    },
    {
      key: "filed",
      header: "Filed",
      hideBelow: "xl",
      className: "w-24",
      cell: (row) => <span className="text-muted-foreground">{relativeTime(row.createdAt)}</span>,
    },
  ];

  const empty = (
    <EmptyState icon={<Inbox />} title={emptyTitle} description={emptyDescription} action={emptyAction} />
  );

  return (
    <>
      <div className="hidden min-h-0 flex-1 flex-col md:flex">
        <DataTable
          rows={rows}
          columns={columns}
          loading={loading}
          onRowClick={onOpen}
          label="Requests"
          empty={empty}
        />
      </div>
      <div className="flex min-h-0 flex-1 flex-col md:hidden">
        {!loading && rows.length === 0 ? empty : <RequestList rows={rows} loading={loading} onOpen={onOpen} />}
      </div>
    </>
  );
}
