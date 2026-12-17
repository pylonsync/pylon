"use client";

import { useEffect, type ReactNode } from "react";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";

/** The width where the page shows the contact details in a side panel (Tailwind `xl`). */
export const DETAILS_PANEL_QUERY = "(min-width: 80rem)";

/**
 * The contact details in a sheet, for widths below `xl`. At `xl` and up the
 * page shows the same details in a side panel, so the sheet closes when the
 * window reaches that width. Otherwise its backdrop stays over the page.
 */
export function ContactDetailsSheet({
  open,
  onOpenChange,
  description,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  description: string;
  children: ReactNode;
}) {
  useEffect(() => {
    if (!open) return;
    const query = window.matchMedia(DETAILS_PANEL_QUERY);
    if (query.matches) {
      onOpenChange(false);
      return;
    }
    const onChange = (event: MediaQueryListEvent) => {
      if (event.matches) onOpenChange(false);
    };
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, [open, onOpenChange]);

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent side="right" className="w-[min(360px,92vw)] gap-0 bg-rail p-0 xl:hidden">
        <SheetHeader className="sr-only">
          <SheetTitle>Contact details</SheetTitle>
          <SheetDescription>{description}</SheetDescription>
        </SheetHeader>
        {children}
      </SheetContent>
    </Sheet>
  );
}
