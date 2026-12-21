import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";

const LABEL: Record<string, string> = {
  pending: "Pending",
  accepted: "Accepted",
  declined: "Declined",
  active: "Listed",
  sold: "Sold",
};

const DOT: Record<string, string> = {
  pending: "bg-signal",
  accepted: "bg-success",
  sold: "bg-success",
};

/** An offer or listing status: a neutral outline badge. The dot carries the color. */
export function StatusBadge({ status }: { status: string }) {
  return (
    <Badge variant="outline" className={cn("shrink-0", status === "declined" && "text-muted-foreground")}>
      {DOT[status] ? <span aria-hidden="true" className={cn("size-1.5 rounded-full", DOT[status])} /> : null}
      {LABEL[status] ?? status}
    </Badge>
  );
}
