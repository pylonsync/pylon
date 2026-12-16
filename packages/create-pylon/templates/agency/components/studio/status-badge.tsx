import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import type { StatusTone } from "@/lib/studio";

const DOT: Record<StatusTone, string> = {
  amber: "bg-amber-500",
  green: "bg-green-600",
  blue: "bg-blue-600",
  red: "bg-red-600",
  gray: "bg-muted-foreground/40",
};

/** A neutral outline badge. A dot carries the status color. */
export function StatusBadge({ label, tone }: { label: string; tone: StatusTone }) {
  return (
    <Badge variant="outline" className="gap-1.5 font-normal text-muted-foreground">
      <span aria-hidden="true" className={cn("size-1.5 rounded-full", DOT[tone])} />
      {label}
    </Badge>
  );
}
