"use client";

import type { ReactNode } from "react";
import { Search } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Separator } from "@/components/ui/separator";
import { SidebarTrigger } from "@/components/ui/sidebar";
import { cn } from "@/lib/utils";
import { useShell } from "@/components/app-shell";

/**
 * The bar at the top of every view: title on the left, actions on the right.
 * It has a fixed height, so the content below it does not move between pages.
 *
 * Below the `md` breakpoint it also has the button that opens the sidebar and
 * a search button.
 */
export function PageHeader({
  title,
  count,
  leading,
  children,
  className,
}: {
  title: string;
  /** Shown beside the title. Pass the same number the sidebar shows. */
  count?: number;
  /** Rendered before the title, such as a back link on a detail page. */
  leading?: ReactNode;
  children?: ReactNode;
  className?: string;
}) {
  const shell = useShell();
  return (
    <header
      className={cn(
        "flex h-13 shrink-0 items-center justify-between gap-2 border-b px-3 md:gap-3 md:px-5",
        className,
      )}
    >
      <div className="flex min-w-0 items-center gap-1.5">
        {shell ? (
          <>
            <SidebarTrigger className="-ml-1 md:hidden" />
            <Separator orientation="vertical" className="mr-1 h-4 md:hidden" />
          </>
        ) : null}
        {leading}
        <h1 className="truncate text-sm font-semibold">{title}</h1>
        {typeof count === "number" ? (
          <Badge variant="secondary" className="tabular ml-0.5">
            {count}
          </Badge>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center gap-1.5 md:gap-2">
        {shell ? (
          <Button
            variant="ghost"
            size="icon"
            onClick={shell.openCommand}
            aria-label="Search"
            className="md:hidden"
          >
            <Search />
          </Button>
        ) : null}
        {children}
      </div>
    </header>
  );
}
