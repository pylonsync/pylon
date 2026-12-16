"use client";

import type { ReactNode } from "react";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Toaster } from "@/components/ui/toast";
import { AppSidebar, type AppSidebarProps } from "@/components/app-sidebar";

/**
 * The page frame: the sidebar, and the main column that holds the view. Each
 * view scrolls inside itself, so the frame never scrolls.
 */
export function AppShell({ sidebar, children }: { sidebar: AppSidebarProps; children: ReactNode }) {
  return (
    <>
      <SidebarProvider className="h-dvh min-h-0 overflow-hidden">
        <AppSidebar {...sidebar} />
        <SidebarInset className="min-h-0 min-w-0 overflow-hidden">{children}</SidebarInset>
      </SidebarProvider>
      <Toaster />
    </>
  );
}
