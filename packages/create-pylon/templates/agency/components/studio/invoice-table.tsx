"use client";

import type { ReactNode } from "react";
import { Download, Eye, MoreHorizontal, Pencil, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { money, type InvoiceRow } from "@/lib/agency";
import { INVOICE_STATUS, INVOICE_STATUS_OPTIONS, statusInfo } from "@/lib/studio";
import { StatusBadge } from "./status-badge";

export interface InvoiceHandlers {
  onView: (invoice: InvoiceRow) => void;
  onEdit: (invoice: InvoiceRow) => void;
  onDownload: (invoice: InvoiceRow) => void;
  onSetStatus: (invoice: InvoiceRow, status: string) => void;
  onDelete: (invoice: InvoiceRow) => void;
}

/** Invoices with their amount and status. A click on a row shows the invoice. */
export function InvoiceTable({
  invoices,
  busyId,
  empty,
  handlers,
}: {
  invoices: InvoiceRow[];
  busyId: string | null;
  empty: ReactNode;
  handlers: InvoiceHandlers;
}) {
  const columns: ColumnDef<InvoiceRow>[] = [
    {
      key: "number",
      header: "Invoice",
      className: "w-auto",
      cell: (invoice) => (
        <span className="flex min-w-0 flex-col">
          <span className="truncate font-mono text-xs font-medium">{invoice.number}</span>
          <span className="truncate text-muted-foreground">{invoice.clientName}</span>
        </span>
      ),
    },
    {
      key: "project",
      header: "Project",
      hideBelow: "lg",
      className: "w-[24%]",
      cell: (invoice) => <span className="text-muted-foreground">{invoice.projectTitle || "None"}</span>,
    },
    {
      key: "due",
      header: "Due",
      hideBelow: "md",
      className: "w-28",
      cell: (invoice) => <span className="tabular-nums text-muted-foreground">{invoice.dueAt || "None"}</span>,
    },
    { key: "amount", header: "Amount", numeric: true, className: "w-28", cell: (invoice) => money(invoice.amountCents) },
    {
      key: "status",
      header: "Status",
      hideBelow: "sm",
      className: "w-28",
      cell: (invoice) => {
        const status = statusInfo(INVOICE_STATUS, invoice.status);
        return <StatusBadge label={status.label} tone={status.tone} />;
      },
    },
    {
      key: "actions",
      header: "",
      className: "w-16",
      cell: (invoice) => (
        <span>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-sm"
                  disabled={busyId === invoice.id}
                  aria-label={`Actions for ${invoice.number}`}
                />
              }
            >
              <MoreHorizontal />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-52">
              <DropdownMenuItem onSelect={() => handlers.onView(invoice)}>
                <Eye />
                View
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => handlers.onEdit(invoice)}>
                <Pencil />
                Edit
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => handlers.onDownload(invoice)}>
                <Download />
                Download the PDF
              </DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuGroup>
                <DropdownMenuLabel>Status</DropdownMenuLabel>
                <DropdownMenuRadioGroup
                  value={invoice.status}
                  onValueChange={(status: string) => {
                    if (status !== invoice.status) handlers.onSetStatus(invoice, status);
                  }}
                >
                  {INVOICE_STATUS_OPTIONS.map((option) => (
                    <DropdownMenuRadioItem key={option.value} value={option.value} closeOnSelect>
                      {option.label}
                    </DropdownMenuRadioItem>
                  ))}
                </DropdownMenuRadioGroup>
              </DropdownMenuGroup>
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => handlers.onDelete(invoice)}>
                <Trash2 />
                Delete
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </span>
      ),
    },
  ];

  return (
    <div className="overflow-hidden rounded-xl border">
      <DataTable label="Invoices" rows={invoices} columns={columns} onRowClick={handlers.onView} empty={empty} />
    </div>
  );
}
