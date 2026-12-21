import { Badge } from "@/components/ui/badge";

const LABEL: Record<string, string> = {
  pending: "To confirm",
  confirmed: "Confirmed",
  cancelled: "Cancelled",
};

/** A reservation's status. Only "To confirm" is filled, because it needs the owner. */
export function StatusBadge({ status }: { status: string }) {
  if (status === "pending") return <Badge>{LABEL.pending}</Badge>;
  return (
    <Badge variant="outline" className={status === "cancelled" ? "text-muted-foreground" : undefined}>
      {LABEL[status] ?? status}
    </Badge>
  );
}
