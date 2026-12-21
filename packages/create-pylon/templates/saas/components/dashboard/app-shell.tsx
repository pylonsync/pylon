"use client";

import type { ReactNode } from "react";
import { Link } from "@pylonsync/react";
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from "@/components/ui/breadcrumb";
import { Separator } from "@/components/ui/separator";
import { SidebarInset, SidebarProvider, SidebarTrigger } from "@/components/ui/sidebar";
import { Toaster } from "@/components/ui/toast";
import { AppSidebar, type AppSidebarProps } from "./app-sidebar";

/**
 * The dashboard frame: the sidebar on a grey frame, and the page in a white
 * panel with a breadcrumb bar. Below the `md` breakpoint the bar also has the
 * button that opens the sidebar.
 */
export function AppShell({
  sidebar,
  title,
  parent,
  children,
}: {
  sidebar: AppSidebarProps;
  title: string;
  /** The breadcrumb parent, such as Projects on a project's board. */
  parent?: { label: string; href: string };
  children: ReactNode;
}) {
  return (
    <>
      <SidebarProvider data-app-shell>
        <AppSidebar {...sidebar} />
        <SidebarInset className="min-w-0">
          {/* The root layout sets viewport-fit=cover, so the phone header
              pads itself away from the notch and the rounded corners. */}
          <header className="sticky top-0 z-20 flex h-[calc(3rem+env(safe-area-inset-top,0px))] shrink-0 items-center gap-2 border-b bg-background/90 pt-[env(safe-area-inset-top,0px)] pr-[max(0.75rem,env(safe-area-inset-right))] pl-[max(0.75rem,env(safe-area-inset-left))] backdrop-blur md:static md:h-12 md:rounded-t-xl md:bg-transparent md:px-6 md:pt-0 md:backdrop-blur-none">
            <SidebarTrigger className="-ml-1 md:hidden" aria-label="Open navigation" />
            <Separator orientation="vertical" className="mr-1 h-4 md:hidden" />
            <Breadcrumb className="min-w-0">
              <BreadcrumbList className="flex-nowrap">
                {parent ? (
                  <>
                    <BreadcrumbItem className="max-sm:hidden">
                      <BreadcrumbLink render={<Link href={parent.href} />}>{parent.label}</BreadcrumbLink>
                    </BreadcrumbItem>
                    <BreadcrumbSeparator className="max-sm:hidden" />
                  </>
                ) : null}
                <BreadcrumbItem className="min-w-0">
                  <BreadcrumbPage className="truncate" title={title}>
                    {title}
                  </BreadcrumbPage>
                </BreadcrumbItem>
              </BreadcrumbList>
            </Breadcrumb>
          </header>
          <div className="min-w-0 flex-1 pt-6 pr-[max(1rem,env(safe-area-inset-right))] pb-[calc(1.5rem+env(safe-area-inset-bottom,0px))] pl-[max(1rem,env(safe-area-inset-left))] sm:px-6 md:px-8 md:pt-8 md:pb-8">
            {children}
          </div>
        </SidebarInset>
      </SidebarProvider>
      <Toaster />
    </>
  );
}
