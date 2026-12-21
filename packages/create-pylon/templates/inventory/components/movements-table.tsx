import type { ReactNode } from "react";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { DeltaText } from "@/components/delta-text";
import { PersonAvatar } from "@/components/person-avatar";
import { relativeTime } from "@/lib/format";
import { reasonById, type Movement } from "@/lib/stock";

/** Movements in the ledger. A row opens its product. */
export function MovementsTable({
  movements,
  loading,
  empty,
  productName,
  actorName,
  onOpen,
}: {
  movements: Movement[];
  loading?: boolean;
  empty: ReactNode;
  productName: (id: string | null | undefined) => string | null;
  actorName: (id: string | null | undefined) => string | null;
  onOpen: (movement: Movement) => void;
}) {
  const reason = (row: Movement) => reasonById(row.reason)?.label ?? row.reason;
  const columns: ColumnDef<Movement>[] = [
    {
      key: "when",
      header: "When",
      className: "w-20 md:w-24",
      cell: (row) => (
        <time className="text-muted-foreground" dateTime={row.createdAt ?? undefined}>
          {relativeTime(row.createdAt)}
        </time>
      ),
    },
    {
      key: "product",
      header: "Product",
      className: "md:w-[30%]",
      cell: (row) => (
        <span className="min-w-0">
          <span className="block truncate font-medium">{productName(row.productId) ?? "—"}</span>
          <span className="block truncate text-xs text-muted-foreground md:hidden">{reason(row)}</span>
        </span>
      ),
    },
    {
      key: "reason",
      header: "Reason",
      hideBelow: "md",
      className: "w-36",
      cell: (row) => <span className="text-muted-foreground">{reason(row)}</span>,
    },
    {
      key: "delta",
      header: "Change",
      numeric: true,
      className: "w-20 md:w-24",
      cell: (row) => <DeltaText delta={row.delta} className="font-medium" />,
    },
    {
      key: "note",
      header: "Note",
      hideBelow: "lg",
      cell: (row) => <span className="text-muted-foreground">{row.note ?? "—"}</span>,
    },
    {
      key: "who",
      header: "By",
      hideBelow: "sm",
      className: "w-44",
      cell: (row) => {
        const name = actorName(row.actorId) ?? row.actorName ?? null;
        return name ? (
          <span className="flex min-w-0 items-center gap-2">
            <PersonAvatar name={name} size="sm" />
            <span className="truncate text-muted-foreground">{name}</span>
          </span>
        ) : (
          <span className="text-muted-foreground">—</span>
        );
      },
    },
  ];

  return (
    <DataTable
      rows={movements}
      columns={columns}
      loading={loading}
      label="Stock movements"
      onRowClick={onOpen}
      empty={empty}
    />
  );
}
