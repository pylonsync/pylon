import React from "react";
import { cn } from "@/lib/utils";
import { initials } from "@/lib/chat";

interface AvatarProps {
  name: string;
  size?: "xs" | "sm" | "md";
  online?: boolean;
  className?: string;
}

const SIZES = {
  xs: "size-5 text-[9px]",
  sm: "size-7 text-[11px]",
  md: "size-9 text-[13px]",
} as const;

/** Initials on a neutral circle. */
export function Avatar({ name, size = "md", online, className }: AvatarProps) {
  return (
    <span className={cn("relative inline-flex shrink-0", className)}>
      <span
        aria-hidden
        className={cn(
          "inline-flex items-center justify-center rounded-full bg-muted font-semibold tracking-tight text-muted-foreground shadow-[inset_0_0_0_1px_var(--border)] select-none",
          SIZES[size],
        )}
      >
        {initials(name)}
      </span>
      {online ? (
        <span
          aria-hidden
          className="absolute -right-0.5 -bottom-0.5 size-2.5 rounded-full bg-online ring-2 ring-[var(--avatar-ring,var(--background))]"
        />
      ) : null}
    </span>
  );
}
