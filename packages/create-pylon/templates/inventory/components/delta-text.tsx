import { cn } from "@/lib/utils";
import { signedQuantity } from "@/lib/stock";

/** A signed quantity: stock in reads in the positive color, stock out in red. */
export function DeltaText({ delta, className }: { delta: number; className?: string }) {
  return (
    <span
      className={cn(
        "tabular",
        delta > 0 ? "text-positive" : delta < 0 ? "text-destructive" : "text-muted-foreground",
        className,
      )}
    >
      {signedQuantity(delta)}
    </span>
  );
}
