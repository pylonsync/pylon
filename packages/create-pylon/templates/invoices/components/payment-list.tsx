import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { relativeTime } from "@/lib/format";
import { money, type Payment } from "@/lib/billing";

/** The payments recorded against one invoice, newest first. */
export function PaymentList({
  payments,
  now,
}: {
  payments: Array<Payment & { reference?: string | null }>;
  /** Injectable so the times are deterministic in a test. */
  now?: number;
}) {
  if (payments.length === 0) return null;
  const ordered = [...payments].sort((a, b) => (b.paidAt ?? "").localeCompare(a.paidAt ?? ""));
  return (
    <section aria-labelledby="payments-heading" className="flex flex-col gap-3">
      <h2 id="payments-heading" className="text-sm font-semibold">
        Payments
        <span className="tabular ml-1.5 font-normal text-muted-foreground">{ordered.length}</span>
      </h2>
      <div className="overflow-hidden rounded-xl border bg-card">
        <Table aria-label="Payments" className="table-fixed">
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              <TableHead className="w-32 pl-4">Amount</TableHead>
              <TableHead className="w-24">Method</TableHead>
              <TableHead className="hidden sm:table-cell">Reference</TableHead>
              <TableHead className="w-28 pr-4 text-right">Received</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {ordered.map((payment) => (
              <TableRow key={payment.id}>
                <TableCell className="tabular pl-4 font-medium">{money(payment.amountCents)}</TableCell>
                <TableCell className="capitalize text-muted-foreground">{payment.method ?? "other"}</TableCell>
                <TableCell className="hidden truncate text-muted-foreground sm:table-cell">
                  {payment.reference ?? "—"}
                </TableCell>
                <TableCell className="pr-4 text-right text-muted-foreground">
                  <time dateTime={payment.paidAt ?? undefined}>{relativeTime(payment.paidAt, now)}</time>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
    </section>
  );
}
