"use client";

import { useState } from "react";
import { Download, Pencil } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Separator } from "@/components/ui/separator";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { money, parseLineItems, type ClientRow, type InvoiceRow } from "@/lib/agency";
import { INVOICE_STATUS, statusInfo } from "@/lib/studio";
import { StatusBadge } from "./status-badge";

export interface StudioIdentity {
  name: string;
  addressLines: string[];
  paymentTerms: string;
  footerNote: string;
}

/** The invoice as the client sees it in the PDF, with Edit and Download. */
export function InvoicePreview({
  invoice,
  client,
  studio,
  onOpenChange,
  onEdit,
  onDownload,
}: {
  invoice: InvoiceRow | null;
  client?: ClientRow;
  studio: StudioIdentity;
  onOpenChange: (open: boolean) => void;
  onEdit: (invoice: InvoiceRow) => void;
  onDownload: (invoice: InvoiceRow) => Promise<void>;
}) {
  const [downloading, setDownloading] = useState(false);
  return (
    <Dialog open={invoice !== null} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90dvh] gap-0 overflow-hidden p-0 sm:max-w-2xl">
        {invoice ? (
          <>
            <DialogHeader className="border-b p-4">
              <DialogTitle className="font-mono">{invoice.number}</DialogTitle>
              <DialogDescription>
                {invoice.clientName}, {money(invoice.amountCents)}
              </DialogDescription>
            </DialogHeader>
            <div className="overflow-y-auto px-6 py-6 text-sm sm:px-8">
              <InvoiceDocument invoice={invoice} client={client} studio={studio} />
            </div>
            <DialogFooter className="m-0 border-t p-4">
              <Button variant="outline" onClick={() => onEdit(invoice)}>
                <Pencil />
                Edit
              </Button>
              <Button
                disabled={downloading}
                onClick={async () => {
                  setDownloading(true);
                  try {
                    await onDownload(invoice);
                  } catch {
                    // The caller shows the error.
                  } finally {
                    setDownloading(false);
                  }
                }}
              >
                <Download />
                {downloading ? "Preparing the PDF…" : "Download the PDF"}
              </Button>
            </DialogFooter>
          </>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function InvoiceDocument({
  invoice,
  client,
  studio,
}: {
  invoice: InvoiceRow;
  client?: ClientRow;
  studio: StudioIdentity;
}) {
  const items = parseLineItems(invoice.lineItems);
  const rows = items.length > 0 ? items : [{ description: "Services", quantity: 1, unitCents: invoice.amountCents }];
  const status = statusInfo(INVOICE_STATUS, invoice.status);
  return (
    <article aria-label={`Invoice ${invoice.number}`}>
      <div className="flex flex-wrap items-start justify-between gap-6">
        <div>
          <p className="text-base font-semibold">{studio.name}</p>
          {studio.addressLines.map((line) => (
            <p key={line} className="text-xs text-muted-foreground">
              {line}
            </p>
          ))}
        </div>
        <div className="flex flex-col items-end gap-1 text-right">
          <p className="font-mono text-sm font-semibold">Invoice {invoice.number}</p>
          <StatusBadge label={status.label} tone={status.tone} />
        </div>
      </div>
      <Separator className="my-6" />
      <div className="flex flex-wrap items-start justify-between gap-6">
        <dl className="min-w-0 [overflow-wrap:anywhere]">
          <dt className="text-xs text-muted-foreground">Bill to</dt>
          <dd className="mt-1 font-medium">{invoice.clientName}</dd>
          {client?.company ? <dd className="text-xs text-muted-foreground">{client.company}</dd> : null}
          {client?.email ? <dd className="text-xs text-muted-foreground">{client.email}</dd> : null}
        </dl>
        <dl className="grid w-56 grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
          {invoice.projectTitle ? <Meta label="Project" value={invoice.projectTitle} /> : null}
          {invoice.issuedAt ? <Meta label="Issued" value={invoice.issuedAt} /> : null}
          {invoice.dueAt ? <Meta label="Due" value={invoice.dueAt} /> : null}
          <Meta label="Terms" value={studio.paymentTerms} />
        </dl>
      </div>
      <Table className="mt-6">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead className="pl-0">Description</TableHead>
            <TableHead className="text-right">Qty</TableHead>
            <TableHead className="text-right">Unit</TableHead>
            <TableHead className="pr-0 text-right">Amount</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((item, index) => (
            <TableRow key={index} className="hover:bg-transparent">
              <TableCell className="pl-0 whitespace-normal">{item.description}</TableCell>
              <TableCell className="text-right tabular-nums">{item.quantity}</TableCell>
              <TableCell className="text-right tabular-nums">{money(item.unitCents)}</TableCell>
              <TableCell className="pr-0 text-right tabular-nums">
                {money(Math.round(item.quantity * item.unitCents))}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      <div className="mt-4 flex justify-end">
        <p className="flex w-56 items-baseline justify-between">
          <span className="font-semibold">Total due</span>
          <span className="text-lg font-semibold tabular-nums">{money(invoice.amountCents)}</span>
        </p>
      </div>
      {invoice.notes ? (
        <div className="mt-8">
          <p className="text-xs text-muted-foreground">Notes</p>
          <p className="mt-1 whitespace-pre-wrap text-muted-foreground">{invoice.notes}</p>
        </div>
      ) : null}
      <p className="mt-10 text-center text-xs text-muted-foreground">{studio.footerNote}</p>
    </article>
  );
}

function Meta({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 text-right font-medium [overflow-wrap:anywhere]">{value}</dd>
    </>
  );
}
