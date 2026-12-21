"use client";

import { useEffect, useMemo, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { FileText, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { saveThenRefresh } from "@/lib/save-then-refresh";
import { EmptyState } from "@/components/empty-state";
import { ConfirmDialog } from "@/components/studio/confirm-dialog";
import { FilterTabs } from "@/components/studio/filter-tabs";
import { InvoicePreview } from "@/components/studio/invoice-preview";
import { InvoiceSheet, type InvoiceDraft } from "@/components/studio/invoice-sheet";
import { InvoiceTable } from "@/components/studio/invoice-table";
import { PageHeader } from "@/components/studio/page-header";
import { PanelSkeleton } from "@/components/studio/panel-skeleton";
import { StatCards } from "@/components/studio/stat-cards";
import {
  money,
  type ClientRow,
  type InvoiceRow,
  type OwnerClientsResult,
  type OwnerInvoicesResult,
  type ProjectRow,
} from "@/lib/agency";
import { siteConfig } from "@/lib/site.config";
import { INVOICE_STATUS, invoiceTotals, isOutstanding, nextInvoiceNumber, orderedProjects } from "@/lib/studio";
import { downloadInvoicePdf } from "./download-invoice";

type Filter = "all" | "outstanding" | "paid" | "draft";

/**
 * `/dashboard/invoices`: billing. Invoices hold amounts and client details,
 * so they load through the owner-only `invoicesForOwner`.
 */
export function InvoicesPanel() {
  const [invoices, setInvoices] = useState<InvoiceRow[] | null>(null);
  const [clients, setClients] = useState<ClientRow[]>([]);
  const { data: projects } = db.useQuery<ProjectRow>("Project");
  const [filter, setFilter] = useState<Filter>("all");
  const [viewingId, setViewingId] = useState<string | null>(null);
  const [editing, setEditing] = useState<InvoiceRow | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const [deleting, setDeleting] = useState<InvoiceRow | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  async function load() {
    const [inv, cl] = await Promise.all([
      callFn<OwnerInvoicesResult>("invoicesForOwner", {}),
      callFn<OwnerClientsResult>("clientsForOwner", {}),
    ]);
    if (inv.authorized) setInvoices(inv.invoices);
    if (cl.authorized) setClients(cl.clients);
  }
  useEffect(() => {
    void reportFailure("The invoices did not load", load).catch(() => {});
  }, []);

  const totals = useMemo(() => invoiceTotals(invoices ?? []), [invoices]);
  const viewing = invoices?.find((invoice) => invoice.id === viewingId) ?? null;
  const clientFor = (invoice: InvoiceRow) => clients.find((client) => client.id === invoice.clientId);

  function edit(invoice: InvoiceRow | null) {
    setViewingId(null);
    setEditing(invoice);
    setSheetOpen(true);
  }

  function download(invoice: InvoiceRow) {
    return reportFailure("The PDF did not download", async () => {
      await downloadInvoicePdf(invoice, clientFor(invoice));
      toast(`${invoice.number}.pdf is downloaded`);
    });
  }

  async function setStatus(invoice: InvoiceRow, status: string) {
    setBusyId(invoice.id);
    try {
      await saveThenRefresh(
        "The status did not change",
        () => callFn("setInvoiceStatus", { id: invoice.id, status }),
        load,
        `${invoice.number} is ${INVOICE_STATUS[status as keyof typeof INVOICE_STATUS]?.label.toLowerCase() ?? status}`,
      );
    } finally {
      setBusyId(null);
    }
  }

  async function save(draft: InvoiceDraft, changes: Partial<InvoiceDraft>) {
    // A new invoice sends every field. An edit sends only the changed fields.
    // An empty projectId removes the project.
    const fields = editing ? changes : draft;
    await saveThenRefresh(
      "The invoice did not save",
      () =>
        callFn("upsertInvoice", {
          id: editing?.id,
          number: fields.number?.trim(),
          clientId: fields.clientId,
          projectId: editing ? fields.projectId : fields.projectId || undefined,
          lineItems: fields.lineItems,
          status: fields.status,
          issuedAt: fields.issuedAt,
          dueAt: fields.dueAt,
          notes: fields.notes?.trim(),
        }),
      load,
      editing ? `${draft.number.trim()} is saved` : `${draft.number.trim()} is added`,
    );
  }

  async function remove(invoice: InvoiceRow) {
    await saveThenRefresh(
      "The invoice was not deleted",
      () => callFn("deleteInvoice", { id: invoice.id }),
      load,
      `${invoice.number} is deleted`,
    );
  }

  if (!invoices) return <PanelSkeleton />;

  const table = (rows: InvoiceRow[]) => (
    <InvoiceTable
      invoices={rows}
      busyId={busyId}
      handlers={{
        onView: (invoice) => setViewingId(invoice.id),
        onEdit: edit,
        onDownload: (invoice) => void download(invoice).catch(() => {}),
        onSetStatus: (invoice, status) => void setStatus(invoice, status).catch(() => {}),
        onDelete: setDeleting,
      }}
      empty={
        <EmptyState
          className="border"
          icon={<FileText />}
          title="No invoices"
          description="Add an invoice to bill a client. You can download each invoice as a PDF."
          action={<Button onClick={() => edit(null)}>New invoice</Button>}
        />
      }
    />
  );
  const by = (test: (invoice: InvoiceRow) => boolean) => invoices.filter(test);

  return (
    <>
      <PageHeader title="Invoices" description="Bill clients, download each invoice as a PDF, and see what is paid. Only you can see invoices.">
        <Button onClick={() => edit(null)}>
          <Plus />
          New invoice
        </Button>
      </PageHeader>
      <div className="flex flex-col gap-8 p-4 md:p-8">
        <StatCards
          stats={[
            { label: "Paid", value: money(totals.paid) },
            { label: "Outstanding", value: money(totals.outstanding) },
            { label: "Invoices", value: String(invoices.length) },
          ]}
        />
        <FilterTabs<Filter>
          label="Invoices"
          value={filter}
          onValueChange={setFilter}
          tabs={[
            { value: "all", label: "All", count: invoices.length, content: table(invoices) },
            { value: "outstanding", label: "Outstanding", count: by(isOutstanding).length, content: table(by(isOutstanding)) },
            { value: "paid", label: "Paid", count: by((i) => i.status === "paid").length, content: table(by((i) => i.status === "paid")) },
            { value: "draft", label: "Draft", count: by((i) => i.status === "draft").length, content: table(by((i) => i.status === "draft")) },
          ]}
        />
      </div>
      <InvoicePreview
        invoice={viewing}
        client={viewing ? clientFor(viewing) : undefined}
        studio={{ name: siteConfig.brand.name, ...siteConfig.billing }}
        onOpenChange={(next) => (next ? null : setViewingId(null))}
        onEdit={edit}
        onDownload={download}
      />
      <InvoiceSheet
        open={sheetOpen}
        invoice={editing}
        clients={clients}
        projects={orderedProjects(projects)}
        nextNumber={nextInvoiceNumber(invoices)}
        onOpenChange={setSheetOpen}
        onSave={save}
      />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(next) => (next ? null : setDeleting(null))}
        title={`Delete ${deleting?.number ?? "this invoice"}?`}
        description="The invoice goes away from your records. You cannot undo this."
        onConfirm={async () => {
          if (deleting) await remove(deleting);
        }}
      />
    </>
  );
}
