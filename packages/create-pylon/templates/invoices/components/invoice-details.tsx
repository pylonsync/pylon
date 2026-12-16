import type { ReactNode } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { OptionSelect } from "@/components/option-select";
import { STATUSES, type Invoice } from "@/lib/billing";

const STATUS_OPTIONS = STATUSES.map((status) => ({ value: status.id, label: status.label }));
/** An issued invoice cannot return to draft. */
const ISSUED_OPTIONS = STATUS_OPTIONS.filter((option) => option.value !== "draft");
/** An empty draft cannot leave draft. */
const EMPTY_DRAFT_OPTIONS = STATUS_OPTIONS.filter((option) => option.value === "draft");
/** The client option that means "no client". */
const NO_CLIENT = "none";

function longDate(iso: string | null | undefined): string {
  if (!iso) return "—";
  return new Date(iso).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" });
}

/** The facts of one invoice. Status and client are selects. */
export function InvoiceDetails({
  invoice,
  clients,
  lineCount,
  onStatusChange,
  onClientChange,
}: {
  invoice: Invoice;
  clients: Array<{ id: string; name: string }>;
  /** A draft with no lines cannot be sent, paid or voided. */
  lineCount: number;
  onStatusChange: (status: string) => void;
  /** Null removes the client. */
  onClientChange: (clientId: string | null) => void;
}) {
  const clientOptions = [
    { value: NO_CLIENT, label: "No client" },
    ...clients.map((client) => ({ value: client.id, label: client.name })),
  ];
  return (
    <Card size="sm">
      <CardContent>
        <dl className="grid grid-cols-2 gap-4 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.5fr)_minmax(0,1fr)_minmax(0,1fr)]">
          <Fact label="Status" htmlFor="invoice-status">
            <OptionSelect
              id="invoice-status"
              size="sm"
              value={invoice.status}
              options={
                invoice.status !== "draft"
                  ? ISSUED_OPTIONS
                  : lineCount === 0
                    ? EMPTY_DRAFT_OPTIONS
                    : STATUS_OPTIONS
              }
              onValueChange={(status) => status && onStatusChange(status)}
            />
          </Fact>
          <Fact label="Client" htmlFor="invoice-client-select">
            <OptionSelect
              id="invoice-client-select"
              size="sm"
              value={invoice.clientId ?? NO_CLIENT}
              options={clientOptions}
              onValueChange={(id) => onClientChange(id && id !== NO_CLIENT ? id : null)}
            />
          </Fact>
          <Fact label="Issued">
            <span className="tabular">{longDate(invoice.issueDate)}</span>
          </Fact>
          <Fact label="Due">
            <span className="tabular">{longDate(invoice.dueDate)}</span>
          </Fact>
        </dl>
      </CardContent>
    </Card>
  );
}

function Fact({ label, htmlFor, children }: { label: string; htmlFor?: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs font-medium text-muted-foreground">
        {htmlFor ? <label htmlFor={htmlFor}>{label}</label> : label}
      </dt>
      <dd className="mt-1 min-w-0 truncate">{children}</dd>
    </div>
  );
}
