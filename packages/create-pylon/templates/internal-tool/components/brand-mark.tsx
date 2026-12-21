import React from "react";
import { cn } from "@/lib/utils";

/**
 * The product mark: a checked box on the accent square. app/icon.svg draws
 * the same shape for the favicon.
 */
export function BrandMark({ className }: { className?: string }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-flex size-6 shrink-0 items-center justify-center rounded-[7px] bg-primary text-primary-foreground",
        "shadow-[inset_0_1px_0_rgb(255_255_255/0.18),0_1px_2px_rgb(0_0_0/0.12)]",
        className,
      )}
    >
      <svg
        viewBox="0 0 16 16"
        className="size-[66%]"
        fill="none"
        stroke="currentColor"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <rect x="1.75" y="1.75" width="12.5" height="12.5" rx="2.6" strokeWidth="1.6" />
        <path d="M4.9 8.2l2.2 2.2 4-4.3" strokeWidth="1.9" />
      </svg>
    </span>
  );
}
