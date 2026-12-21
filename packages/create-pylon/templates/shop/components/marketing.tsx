import type { ReactNode } from "react";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/utils";

// Server-rendered layout helpers for the storefront pages. Restyle here and
// every page follows. The brand accent (`text-brand`, `bg-brand`) comes from
// CSS vars set on <html> in app/layout.tsx, which read lib/site.config.ts.

// Shared container. The storefront runs wide so product photos stay large.
export const WRAP = "mx-auto w-full max-w-[1360px] px-5 sm:px-8 lg:px-12";

// Pill links styled with the kit's button. `BUTTON_DARK` is the primary
// action; `BUTTON_LINE` sits beside it.
export const BUTTON_DARK = cn(
  buttonVariants(),
  "h-12 gap-2 rounded-full px-7 text-[14.5px] duration-300 ease-out-quint hover:bg-brand",
);
export const BUTTON_LINE = cn(
  buttonVariants({ variant: "outline" }),
  "h-12 gap-2 rounded-full border-ink/25 bg-transparent px-7 text-[14.5px] duration-300 ease-out-quint hover:border-ink",
);

// A section heading in the display serif.
export function SectionHeading({ id, children }: { id?: string; children: ReactNode }) {
  return (
    <h2
      id={id}
      className="font-display text-[2.5rem] font-light leading-[1.02] tracking-[-0.02em] text-balance sm:text-[3.5rem]"
    >
      {children}
    </h2>
  );
}
