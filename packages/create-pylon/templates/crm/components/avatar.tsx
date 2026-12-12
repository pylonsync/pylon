import React from "react";
import { cn } from "@/lib/utils";
import { initials } from "@/lib/pipeline";

export function Avatar({
  name,
  size = "md",
  shape = "round",
  className,
}: {
  name: string | null | undefined;
  size?: "sm" | "md";
  /** Square for an organisation, round for a person. */
  shape?: "round" | "square";
  className?: string;
}) {
  const label = initials(name);
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-flex shrink-0 select-none items-center justify-center font-semibold",
        shape === "square" ? "rounded-md" : "rounded-full",
        size === "sm" ? "size-5 text-[9px]" : "size-6 text-[10px]",
        "bg-muted text-muted-foreground shadow-[inset_0_0_0_1px_var(--color-border)]",
        className,
      )}
    >
      {label}
    </span>
  );
}
