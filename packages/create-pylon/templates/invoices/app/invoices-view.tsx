"use client";

import { useEffect, useState } from "react";
import { callFn, useRouter } from "@pylonsync/react";
import { FileText, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { EmptyState } from "@/components/empty-state";
import { SummaryBar } from "@/components/summary-bar";
import { StatusBadge } from "@/components/status-badge";
import { FilterTabs } from "@/components/filter-tabs";
import { PersonAvatar } from "@/components/person-avatar";
import { NewInvoiceDialog, type InvoiceDraft } from "@/components/new-invoice-dialog";
import {
  INVOICE_TABS,
  daysOverdue,
  displayStatus,
  inInvoiceTab,
  invoiceTabCounts,
  money,
  totals,
} from "@/lib/billing";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type InvoiceRow, type WorkspaceData } from "./workspace";

export function InvoicesView({ openNew }: { openNew?: boolean }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <InvoicesPage data={data} openNew={openNew} />}</Workspace>
    </RequireAuth>
  );
}

function InvoicesPage({ data, openNew }: { data: WorkspaceData; openNew?: boolean }) {
  const router = useRouter();
  const [dialogOpen, setDialogOpen] = useState(Boolean(openNew));
  const [tab, setTab] = useState("all");

  // ?new=invoice from the ⌘K action.
  useEffect(() => {
    if (openNew) setDialogOpen(true);
  }, [openNew]);

  // "c" opens a new invoice. It does nothing while you type.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);
      if (event.key === "c" && !typing && !event.metaKey && !event.ctrlKey) {
        event.preventDefault();
        setDialogOpen(true);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  async function create(draft: InvoiceDraft) {
    try {
      // The server gives the draft the next number in the series, so the
      // client never invents one.
      const result = await callFn<{ id: string; number: string }>("createInvoice", {
        dueInDays: draft.dueInDays,
        taxRateBps: draft.taxRateBps,
        ...(draft.clientId ? { clientId: draft.clientId } : {}),
      });
      toast("Draft created", { description: result?.number });
      if (result?.id) router.push(`/invoices/${result.id}`);
    } catch (err) {
      toast("The invoice was not created", {
        description: err instanceof Error ? err.message : undefined,
      });
      throw err;
    }
  }

  const now = Date.now();
  const view = new Map(
    data.invoices.map((invoice) => {
      const t = totals(invoice, data.items, data.payments);
      return [invoice.id, { t, status: displayStatus(invoice, t.balanceCents, now) }] as const;
    }),
  );
  const info = (row: InvoiceRow) => view.get(row.id)!;

  const columns: ColumnDef<InvoiceRow>[] = [
    {
      key: "number",
      header: "Invoice",
      className: "w-[46%] md:w-[130px]",
      cell: (row) => (
        <span className="min-w-0">
          <span className="tabular block truncate font-medium">{row.number}</span>
          <span className="block truncate text-xs text-muted-foreground md:hidden">
            {data.clientName(row.clientId) ?? "No client"}
          </span>
        </span>
      ),
    },
    {
      key: "client",
      header: "Client",
      hideBelow: "md",
      cell: (row) => {
        const name = data.clientName(row.clientId);
        return name ? (
          <span className="flex min-w-0 items-center gap-2.5">
            <PersonAvatar name={name} size="sm" shape="square" />
            <span className="truncate">{name}</span>
          </span>
        ) : (
          <span className="text-muted-foreground">—</span>
        );
      },
    },
    {
      key: "status",
      header: "Status",
      className: "w-[104px] md:w-[120px]",
      cell: (row) => <StatusBadge status={info(row).status} />,
    },
    {
      key: "due",
      header: "Due",
      hideBelow: "lg",
      className: "w-[120px]",
      cell: (row) => {
        const late = info(row).status === "overdue";
        const days = daysOverdue(row, now);
        if (!row.dueDate) return <span className="text-muted-foreground">—</span>;
        return (
          <span className={late ? "font-medium text-destructive" : "text-muted-foreground"}>
            {late && days !== null
              ? `${days}d overdue`
              : new Date(row.dueDate).toLocaleDateString("en-US", {
                  month: "short",
                  day: "numeric",
                })}
          </span>
        );
      },
    },
    {
      key: "total",
      header: "Total",
      numeric: true,
      hideBelow: "sm",
      className: "w-[120px]",
      cell: (row) => money(info(row).t.totalCents),
    },
    {
      key: "balance",
      header: "Balance",
      numeric: true,
      className: "w-[104px] md:w-[120px]",
      cell: (row) => {
        const balance = info(row).t.balanceCents;
        return (
          <span className={balance > 0 ? "font-medium" : "text-muted-foreground"}>
            {money(balance)}
          </span>
        );
      },
    },
  ];

  const tabCounts = invoiceTabCounts(data.invoices, data.items, data.payments, now);
  // Newest first — an invoice list is read from the top, and the number
  // series already encodes the order.
  const rows = data.invoices
    .filter((invoice) => inInvoiceTab(tab, view.get(invoice.id)!.status))
    .sort((a, b) => b.number.localeCompare(a.number));

  return (
    <>
      <PageHeader title="Invoices" count={data.navCounts["/"]}>
        <Button size="sm" onClick={() => setDialogOpen(true)} title="New invoice (c)">
          <Plus />
          <span className="max-sm:sr-only">New invoice</span>
          <Kbd className="ml-0.5 hidden bg-primary-foreground/15 text-primary-foreground/80 md:inline-flex">
            C
          </Kbd>
        </Button>
      </PageHeader>

      <SummaryBar
        invoices={data.invoices}
        items={data.items}
        payments={data.payments}
        now={now}
      />

      <FilterTabs
        label="Invoice status"
        value={tab}
        onChange={setTab}
        tabs={INVOICE_TABS.map((t) => ({ id: t.id, label: t.label, count: tabCounts[t.id] }))}
      />

      <DataTable
        rows={rows}
        columns={columns}
        loading={data.loading}
        label="Invoices"
        onRowClick={(row) => router.push(`/invoices/${row.id}`)}
        empty={
          <EmptyState
            icon={<FileText />}
            title={tab === "all" ? "No invoices" : "No invoices with this status"}
            description={
              tab === "all"
                ? "Create a draft, add the lines, then mark it as sent. The totals come from the lines and the payments."
                : "Select a different tab to see the other invoices."
            }
            action={
              tab === "all" ? (
                <Button size="sm" onClick={() => setDialogOpen(true)}>
                  <Plus />
                  New invoice
                </Button>
              ) : undefined
            }
          />
        }
      />

      <NewInvoiceDialog
        open={dialogOpen}
        clients={data.clients}
        onOpenChange={setDialogOpen}
        onCreate={create}
      />
    </>
  );
}
