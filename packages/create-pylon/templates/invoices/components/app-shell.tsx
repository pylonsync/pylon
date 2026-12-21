"use client";

import { createContext, useContext, type ReactNode } from "react";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Toaster } from "@/components/ui/toast";
import { AppSidebar, type AppSidebarProps } from "@/components/app-sidebar";

interface ShellControls {
  openCommand: () => void;
}

const ShellContext = createContext<ShellControls | null>(null);

/** The shell's controls, or null outside a shell (a component test). */
export function useShell(): ShellControls | null {
  return useContext(ShellContext);
}

/**
 * The page frame: the sidebar, and the main column that scrolls on its own.
 * From the `md` breakpoint down, the sidebar opens in a sheet from the
 * button in each page header.
 */
export function AppShell({
  sidebar,
  children,
}: {
  sidebar: AppSidebarProps;
  children: ReactNode;
}) {
  return (
    <ShellContext.Provider value={{ openCommand: sidebar.onOpenCommand }}>
      <SidebarProvider className="h-dvh overflow-hidden">
        <AppSidebar {...sidebar} />
        <SidebarInset className="min-w-0 overflow-hidden">{children}</SidebarInset>
      </SidebarProvider>
      <Toaster />
    </ShellContext.Provider>
  );
}
