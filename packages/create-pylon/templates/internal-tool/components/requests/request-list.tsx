import { Link } from "@pylonsync/react";
import { Item } from "@/components/ui/item";
import { Skeleton } from "@/components/ui/skeleton";
import { relativeTime } from "@/lib/format";
import { categoryLabel, formatAmount, withRequestParam, type RequestRow } from "@/lib/requests";
import { StatusLabel } from "./status-label";

/**
 * The requests as a list of rows, for a phone. Each row is a link to its
 * request, and a plain tap opens it with `onOpen`.
 */
export function RequestList({
  rows,
  loading,
  onOpen,
}: {
  rows: RequestRow[];
  loading?: boolean;
  onOpen: (row: RequestRow) => void;
}) {
  if (loading) {
    return (
      <ul className="min-h-0 flex-1 divide-y overflow-auto" aria-hidden="true">
        {Array.from({ length: 6 }).map((_, index) => (
          <li key={index} className="grid gap-2 px-4 py-3">
            <Skeleton className="h-3 w-3/4" />
            <Skeleton className="h-2.5 w-1/2" />
          </li>
        ))}
      </ul>
    );
  }
  return (
    <ul className="min-h-0 flex-1 divide-y overflow-auto" aria-label="Requests">
      {rows.map((row) => {
        const amount = formatAmount(row.amountCents);
        return (
          <li key={row.id}>
            <Item
              className="rounded-none px-4 py-3"
              render={
                <Link
                  href={withRequestParam("/", "", row.id)}
                  onClick={(event) => {
                    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
                    event.preventDefault();
                    onOpen(row);
                  }}
                />
              }
            >
              <span className="grid w-full min-w-0 gap-1">
                <span className="flex min-w-0 items-start justify-between gap-3">
                  <span className="min-w-0 text-sm font-medium [overflow-wrap:anywhere]">{row.title}</span>
                  {amount ? <span className="tabular shrink-0 text-sm">{amount}</span> : null}
                </span>
                <span className="flex min-w-0 items-center justify-between gap-3">
                  <span className="truncate text-xs text-muted-foreground">
                    {row.requesterName} · {categoryLabel(row.category)} · {relativeTime(row.createdAt)}
                  </span>
                  <StatusLabel status={row.status} />
                </span>
              </span>
            </Item>
          </li>
        );
      })}
    </ul>
  );
}
