import type { ReactNode } from "react";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { PersonAvatar } from "@/components/person-avatar";
import { PriorityIcon, StatusBadge } from "@/components/priority-badge";
import { SlaIndicator } from "@/components/sla-indicator";
import { relativeTime } from "@/lib/format";
import { priorityById, queueOrder, ticketNumber, type Ticket } from "@/lib/tickets";

/**
 * The queue, in the kit's table. Rows are ordered by `queueOrder` in
 * lib/tickets.ts: breached first, then priority, then oldest. The top row is
 * the next ticket to work on.
 *
 * A phone shows the subject with the number, customer and assignee under it.
 * Keyboard: ↑/↓ or j/k move between tickets and Enter opens one.
 */
export function TicketTable({
  tickets,
  customerName,
  assigneeName,
  showStatus = true,
  loading,
  empty,
  now,
  onSelect,
}: {
  tickets: Ticket[];
  customerName: (id: string | null | undefined) => string | null;
  assigneeName: (id: string | null | undefined) => string | null;
  /** Off when every row has the same status, such as on the Open tab. */
  showStatus?: boolean;
  /** Show placeholder rows while the first sync runs. */
  loading?: boolean;
  /** Shown in place of the table when there are no tickets. */
  empty?: ReactNode;
  /** Injectable so the SLA and the times are deterministic in a test. */
  now?: number;
  onSelect: (id: string) => void;
}) {
  const columns: ColumnDef<Ticket>[] = [
    {
      key: "priority",
      header: "",
      className: "w-10 pr-0",
      cell: (row) => (
        <PriorityIcon priority={row.priority} title={priorityById(row.priority)?.label} />
      ),
    },
    {
      key: "subject",
      header: "Ticket",
      cell: (row) => {
        const customer = customerName(row.customerId);
        const assignee = assigneeName(row.assigneeId);
        return (
          <span className="block min-w-0">
            <span className="flex min-w-0 items-baseline gap-2.5">
              <span className="tabular hidden w-11 shrink-0 text-xs text-muted-foreground md:inline">
                {ticketNumber(row.id, row.createdAt)}
              </span>
              <span className="truncate font-medium">{row.subject}</span>
              <span className="hidden truncate text-muted-foreground lg:inline">{customer ?? ""}</span>
            </span>
            <span className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground md:hidden">
              <span className="tabular">{ticketNumber(row.id, row.createdAt)}</span>
              <span aria-hidden="true">·</span>
              <span className="truncate">{customer ?? "No customer"}</span>
              <span aria-hidden="true">·</span>
              <span className="shrink-0">{assignee ?? "Unassigned"}</span>
            </span>
          </span>
        );
      },
    },
    {
      key: "sla",
      header: "SLA",
      className: "w-32 text-right",
      cell: (row) => <SlaIndicator ticket={row} now={now} />,
    },
    ...(showStatus
      ? [
          {
            key: "status",
            header: "Status",
            hideBelow: "md" as const,
            className: "w-28",
            cell: (row: Ticket) => <StatusBadge status={row.status} />,
          },
        ]
      : []),
    {
      key: "assignee",
      header: "Agent",
      hideBelow: "md",
      className: "w-16",
      cell: (row) => {
        const assignee = assigneeName(row.assigneeId);
        return assignee ? (
          <span title={assignee} className="flex">
            <PersonAvatar name={assignee} size="sm" />
            <span className="sr-only">{assignee}</span>
          </span>
        ) : (
          <span title="Unassigned" className="flex">
            <span aria-hidden="true" className="size-6 rounded-full border border-dashed border-muted-foreground/50" />
            <span className="sr-only">Unassigned</span>
          </span>
        );
      },
    },
    {
      key: "opened",
      header: "Opened",
      hideBelow: "md",
      numeric: true,
      className: "w-24",
      cell: (row) => (
        <time className="text-muted-foreground" dateTime={row.createdAt ?? undefined}>
          {relativeTime(row.createdAt, now)}
        </time>
      ),
    },
  ];

  return (
    <DataTable
      rows={queueOrder(tickets, now)}
      columns={columns}
      loading={loading}
      empty={empty}
      label="Tickets"
      onRowClick={(row) => onSelect(row.id)}
    />
  );
}
