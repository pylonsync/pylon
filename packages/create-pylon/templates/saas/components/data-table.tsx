import type { KeyboardEvent, ReactNode } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { cn } from "@/lib/utils";

export interface ColumnDef<Row> {
  key: string;
  header: string;
  /** The cell content. */
  cell: (row: Row) => ReactNode;
  /** Right-align a numeric column and use tabular figures. */
  numeric?: boolean;
  /**
   * Hide the column below a breakpoint. Phones keep the first column and the
   * numbers that matter most.
   */
  hideBelow?: "sm" | "md" | "lg" | "xl";
  /** Width and other classes for the header and every cell. */
  className?: string;
}

const HIDE: Record<NonNullable<ColumnDef<unknown>["hideBelow"]>, string> = {
  sm: "hidden sm:table-cell",
  md: "hidden md:table-cell",
  lg: "hidden lg:table-cell",
  xl: "hidden xl:table-cell",
};

/**
 * A list of records in the kit's `Table`. It fills the space it gets and
 * scrolls inside it. The column definitions set the widths.
 *
 * Keyboard: each clickable row is a Tab stop. ↑/↓ (or j/k) move between rows
 * and Enter opens one.
 *
 * A click or key on a control in a cell (a button, a link, or a menu that the
 * button opens) does not open the row. A menu can render inside the row, and
 * React sends events from a portalled one through the row, so the row checks
 * where each event started.
 */
export function DataTable<Row extends { id: string }>({
  rows,
  columns,
  onRowClick,
  loading,
  loadingRows = 8,
  empty,
  label,
}: {
  rows: Row[];
  columns: ColumnDef<Row>[];
  onRowClick?: (row: Row) => void;
  /** Show placeholder rows while the rows load. */
  loading?: boolean;
  /** How many placeholder rows to show. */
  loadingRows?: number;
  empty?: ReactNode;
  /** The accessible name of the table. */
  label?: string;
}) {
  if (!loading && rows.length === 0 && empty) return <>{empty}</>;

  function onRowKey(event: KeyboardEvent<HTMLTableRowElement>, row: Row) {
    if (event.target !== event.currentTarget) return;
    if (event.key === "Enter" && onRowClick) {
      event.preventDefault();
      onRowClick(row);
      return;
    }
    const down = event.key === "ArrowDown" || event.key === "j";
    const up = event.key === "ArrowUp" || event.key === "k";
    if (!down && !up) return;
    event.preventDefault();
    const target = (
      down ? event.currentTarget.nextElementSibling : event.currentTarget.previousElementSibling
    ) as HTMLElement | null;
    target?.focus();
  }

  const cellClass = (column: ColumnDef<Row>, index: number) =>
    cn(
      index === 0 && "pl-4 md:pl-5",
      index === columns.length - 1 && "pr-4 md:pr-5",
      column.numeric && "tabular-nums text-right",
      column.hideBelow && HIDE[column.hideBelow],
      column.className,
    );

  return (
    <div className="min-h-0 flex-1 overflow-auto">
    <Table aria-label={label} className="table-fixed">
      <TableHeader>
        <TableRow className="hover:bg-transparent">
          {columns.map((column, index) => (
            <TableHead key={column.key} scope="col" className={cellClass(column, index)}>
              {column.header}
            </TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>
        {loading
          ? Array.from({ length: loadingRows }).map((_, row) => (
              <TableRow key={`skeleton-${row}`} aria-hidden="true">
                {columns.map((column, index) => (
                  <TableCell key={column.key} className={cn("h-12 md:h-10", cellClass(column, index))}>
                    <Skeleton
                      className={cn(
                        "h-2.5",
                        column.numeric ? "ml-auto w-10" : index === 0 ? "w-3/4" : "w-1/2",
                      )}
                    />
                  </TableCell>
                ))}
              </TableRow>
            ))
          : rows.map((row) => (
              <TableRow
                key={row.id}
                onClick={
                  onRowClick
                    ? (event) => {
                        if (!fromControl(event.currentTarget, event.target)) onRowClick(row);
                      }
                    : undefined
                }
                tabIndex={onRowClick ? 0 : undefined}
                onKeyDown={onRowClick ? (event) => onRowKey(event, row) : undefined}
                className={cn(
                  onRowClick &&
                    "cursor-pointer focus-visible:bg-muted focus-visible:outline-none",
                )}
              >
                {columns.map((column, index) => (
                  <TableCell
                    key={column.key}
                    className={cn("h-12 truncate md:h-10", cellClass(column, index))}
                  >
                    {column.cell(row)}
                  </TableCell>
                ))}
              </TableRow>
            ))}
      </TableBody>
    </Table>
    </div>
  );
}

/** Elements in a cell that handle their own clicks, and popups opened from them. */
const CONTROLS = [
  "a",
  "button",
  "input",
  "label",
  "select",
  "textarea",
  "[role='menu']",
  "[role='menuitem']",
  "[role='menuitemradio']",
  "[role='menuitemcheckbox']",
  "[role='listbox']",
  "[role='option']",
  "[role='dialog']",
  "[role='alertdialog']",
].join(", ");

/** True when an event on `row` started on a control, or outside the row's DOM. */
function fromControl(row: HTMLElement, target: EventTarget): boolean {
  if (!(target instanceof Element) || !row.contains(target)) return true;
  const control = target.closest(CONTROLS);
  return control !== null && row.contains(control);
}
