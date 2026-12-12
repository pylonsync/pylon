import React from "react";
import { initials } from "@/lib/format";
import { cn } from "@/lib/utils";

// Messages-style monogram: initials on a neutral gray disc.
export function Avatar({
  name,
  handle,
  size = 40,
  className,
}: {
  name: string | null | undefined;
  handle: string;
  size?: number;
  className?: string;
}) {
  return (
    <span
      aria-hidden
      className={cn(
        "inline-flex shrink-0 select-none items-center justify-center rounded-full bg-gradient-to-b from-[#a1a1aa] to-[#71717a] font-semibold text-white shadow-[inset_0_1px_0_rgba(255,255,255,0.25)]",
        className,
      )}
      style={{ width: size, height: size, fontSize: Math.round(size * 0.38) }}
    >
      {initials(name, handle)}
    </span>
  );
}
