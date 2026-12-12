import React from "react";
import { cn } from "@/lib/utils";
import { statusById } from "@/lib/billing";

// The pill is neutral; the dot carries the status color. "overdue" is not a
// stored status (lib/billing.ts derives it), and it is the only red one.
const DOT: Record<string, string> = {
  draft: "bg-muted-foreground/50",
  sent: "bg-stage-qualified",
  overdue: "bg-destructive",
  paid: "bg-stage-won",
  void: "bg-muted-foreground/50",
};

const LABEL: Record<string, string> = { overdue: "Overdue" };

export function StatusBadge({
  status,
  className,
}: {
  status: string;
  className?: string;
}) {
  return (
    <span
      className={cn(
        "inline-flex h-5 items-center gap-1.5 rounded bg-foreground/[0.06] px-1.5 text-[11.5px] font-medium whitespace-nowrap text-foreground/80",
        status === "void" && "text-muted-foreground line-through",
        className,
      )}
    >
      <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", DOT[status] ?? "bg-muted-foreground/50")} />
      {LABEL[status] ?? statusById(status)?.label ?? status}
    </span>
  );
}
