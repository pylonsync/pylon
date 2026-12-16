import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";

const LABEL: Record<string, string> = {
  pending: "Awaiting payment",
  paid: "Paid",
  reserved: "Reserved",
  fulfilled: "Fulfilled",
  cancelled: "Cancelled",
};

const DOT: Record<string, string> = {
  paid: "bg-[#5d7a4a]",
  fulfilled: "bg-[#5d7a4a]",
  reserved: "bg-brand",
};

/** An order's status: a neutral outline badge. The dot carries the color. */
export function StatusBadge({ status }: { status: string }) {
  return (
    <Badge variant="outline" className={cn(status === "cancelled" && "text-muted-foreground")}>
      <span aria-hidden className={cn("size-1.5 rounded-full", DOT[status] ?? "bg-muted-foreground/40")} />
      {LABEL[status] ?? status}
    </Badge>
  );
}
