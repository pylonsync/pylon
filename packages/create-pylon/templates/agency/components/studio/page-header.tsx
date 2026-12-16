import type { ReactNode } from "react";
import { Separator } from "@/components/ui/separator";
import { SidebarTrigger } from "@/components/ui/sidebar";

/**
 * The top of each back-office page: the title and a short description on the
 * left, the page actions on the right. Below the md breakpoint it also has the
 * button that opens the sidebar.
 */
export function PageHeader({
  title,
  description,
  live = false,
  children,
}: {
  title: string;
  description: string;
  /** Show that the page updates without a reload. */
  live?: boolean;
  children?: ReactNode;
}) {
  return (
    <header className="flex flex-col gap-4 border-b px-4 py-5 sm:flex-row sm:items-end sm:justify-between md:px-8 md:py-7">
      <div className="min-w-0">
        <div className="flex items-center gap-2">
          <SidebarTrigger className="-ml-1 md:hidden" />
          <Separator orientation="vertical" className="mr-1 h-4 md:hidden" />
          <h1 className="font-display text-3xl leading-none text-ink md:text-[2.5rem]">{title}</h1>
          {live ? (
            <span className="ml-2 inline-flex items-center gap-1.5 text-xs text-muted-foreground">
              <span className="relative flex size-2">
                <span className="absolute inline-flex size-2 animate-ping rounded-full bg-green-500/60" />
                <span className="relative inline-flex size-2 rounded-full bg-green-600" />
              </span>
              Live
            </span>
          ) : null}
        </div>
        <p className="mt-2 max-w-xl text-sm text-muted-foreground">{description}</p>
      </div>
      {children ? <div className="flex shrink-0 flex-wrap items-center gap-2">{children}</div> : null}
    </header>
  );
}
