"use client";

import { useState } from "react";
import { Link, callFn, db, useRouter } from "@pylonsync/react";
import { Banknote, ChevronRight, Send } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { ConfirmDelete } from "@/components/confirm-delete";
import { StatusBadge } from "@/components/status-badge";
import { InvoiceDetails } from "@/components/invoice-details";
import { LineItems } from "@/components/line-items";
import { PaymentList } from "@/components/payment-list";
import { TotalsPanel } from "@/components/totals-panel";
import { PaymentDialog } from "@/components/payment-dialog";
import { displayStatus, money, statusById, totals } from "@/lib/billing";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type WorkspaceData } from "../../workspace";

export function InvoiceView({ invoiceId }: { invoiceId: string }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <InvoicePage data={data} invoiceId={invoiceId} />}</Workspace>
    </RequireAuth>
  );
}

/** A toast that names the error, for a write the server refused. */
function failed(title: string, err: unknown) {
  toast(title, { description: err instanceof Error ? err.message : undefined });
}

function InvoicePage({ data, invoiceId }: { data: WorkspaceData; invoiceId: string }) {
  const router = useRouter();
  const [payOpen, setPayOpen] = useState(false);
  const invoice = data.invoices.find((i) => i.id === invoiceId);

  if (!invoice) {
    return (
      <>
        <PageHeader title="Invoice" />
        <EmptyState
          title={data.loading ? "Loading the invoice…" : "Invoice not found"}
          description={data.loading ? undefined : "Someone deleted it, or the link is wrong."}
          action={
            data.loading ? undefined : (
              <Button size="sm" variant="secondary" render={<Link href="/" />}>
                Back to the invoices
              </Button>
            )
          }
        />
      </>
    );
  }

  const t = totals(invoice, data.items, data.payments);
  const shown = displayStatus(invoice, t.balanceCents);
  const client = data.clients.find((c) => c.id === invoice.clientId);
  const lines = data.items.filter((item) => item.invoiceId === invoice.id);
  const paid = data.payments.filter((payment) => payment.invoiceId === invoice.id);
  // A sent invoice is a document someone is paying against; editing its
  // lines after the fact desyncs it from the copy in their inbox.
  const draft = invoice.status === "draft";

  async function setStatus(status: string) {
    try {
      await callFn("setInvoiceStatus", { invoiceId: invoice!.id, status });
      toast(`Marked as ${statusById(status)?.label.toLowerCase() ?? status}`, { description: invoice!.number });
    } catch (err) {
      failed("The status did not change", err);
    }
  }

  return (
    <>
      <PageHeader
        title={invoice.number}
        leading={
          <Link
            href="/"
            className="hidden items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
          >
            Invoices
            <ChevronRight className="size-3.5" />
          </Link>
        }
      >
        {draft ? (
          <>
            <ConfirmDelete
              title="Delete this draft?"
              description={`${invoice.number} and its lines are deleted for everyone.`}
              onDelete={async () => {
                try {
                  await callFn("deleteDraft", { invoiceId: invoice.id });
                } catch (err) {
                  failed("The draft was not deleted", err);
                  throw err;
                }
                toast("Draft deleted", { description: invoice.number });
                router.push("/");
              }}
            />
            <Button size="sm" disabled={lines.length === 0} onClick={() => void setStatus("sent")}>
              <Send />
              <span className="max-sm:sr-only">Mark as sent</span>
            </Button>
          </>
        ) : null}
        {/* Offered on a sent invoice with a balance. A draft is not issued
            yet, and a void or paid one has nothing to collect. */}
        {invoice.status === "sent" && t.balanceCents > 0 ? (
          <Button size="sm" onClick={() => setPayOpen(true)}>
            <Banknote />
            <span className="max-sm:sr-only">Record payment</span>
          </Button>
        ) : null}
      </PageHeader>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-3xl flex-col gap-6 px-4 py-5 md:px-8 md:py-8">
          <div className="flex flex-wrap items-end justify-between gap-3">
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h2 className="tabular text-2xl font-semibold tracking-tight md:text-3xl">{invoice.number}</h2>
                <StatusBadge status={shown} />
              </div>
              <p className="mt-1 truncate text-muted-foreground">{client?.name ?? "No client"}</p>
            </div>
            <div className="text-right">
              <p className="text-xs text-muted-foreground">{draft ? "Total" : "Balance due"}</p>
              <p
                className={
                  "tabular text-2xl font-semibold tracking-tight md:text-3xl" +
                  (shown === "overdue" ? " text-destructive" : "")
                }
              >
                {money(draft ? t.totalCents : t.balanceCents)}
              </p>
            </div>
          </div>

          <InvoiceDetails
            invoice={invoice}
            clients={data.clients}
            lineCount={lines.length}
            onStatusChange={(status) => void setStatus(status)}
            onClientChange={(clientId) => {
              db.update("Invoice", invoice.id, { clientId }).catch((err) =>
                failed("The client did not change", err),
              );
            }}
          />

          {client?.address ? (
            <div className="text-xs text-muted-foreground">
              <p className="mb-1 font-medium text-foreground">Billed to</p>
              <p className="whitespace-pre-wrap">{client.address}</p>
              {client.taxId ? <p className="mt-1">Tax ID {client.taxId}</p> : null}
            </div>
          ) : null}

          <LineItems
            items={lines}
            editable={draft}
            onAdd={async (line) => {
              try {
                await callFn("saveLineItem", { ...line, invoiceId: invoice.id });
                toast("Line added", { description: line.description });
              } catch (err) {
                failed("The line was not added", err);
                throw err;
              }
            }}
            onUpdate={async (id, line) => {
              try {
                await callFn("saveLineItem", { ...line, invoiceId: invoice.id, lineId: id });
                toast("Line saved", { description: line.description });
              } catch (err) {
                failed("The line was not saved", err);
                throw err;
              }
            }}
            onRemove={async (id) => {
              const line = lines.find((item) => item.id === id);
              try {
                await callFn("removeLineItem", { lineId: id });
                toast("Line removed", { description: line?.description });
              } catch (err) {
                failed("The line was not removed", err);
              }
            }}
          />

          <TotalsPanel totals={t} taxRateBps={invoice.taxRateBps} />

          <PaymentList payments={paid} />
        </div>
      </div>

      <PaymentDialog
        open={payOpen}
        balanceCents={t.balanceCents}
        onOpenChange={setPayOpen}
        onRecord={async (amountCents, method, reference) => {
          try {
            const result = await callFn<{ settled: boolean }>("recordPayment", {
              invoiceId: invoice.id,
              amountCents,
              method,
              ...(reference ? { reference } : {}),
            });
            toast(result?.settled ? "Invoice paid" : "Payment recorded", {
              description: `${money(amountCents)} on ${invoice.number}`,
            });
          } catch (err) {
            failed("The payment was not recorded", err);
            throw err;
          }
        }}
      />
    </>
  );
}
