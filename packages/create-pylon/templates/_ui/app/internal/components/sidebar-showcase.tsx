"use client";

import {
  BarChart3Icon,
  FileTextIcon,
  HandshakeIcon,
  HomeIcon,
  MoreHorizontalIcon,
  PlusIcon,
  SettingsIcon,
  UsersIcon,
} from "lucide-react";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupAction,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInput,
  SidebarInset,
  SidebarMenu,
  SidebarMenuAction,
  SidebarMenuBadge,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
  SidebarProvider,
  SidebarRail,
  SidebarSeparator,
  SidebarTrigger,
} from "@/components/ui/sidebar";
import { Showcase } from "../showcase";

const NAV = [
  { label: "Home", icon: <HomeIcon />, active: false },
  { label: "Deals", icon: <HandshakeIcon />, active: true, count: 12 },
  { label: "Customers", icon: <UsersIcon />, active: false, count: 48 },
  { label: "Invoices", icon: <FileTextIcon />, active: false },
];

/**
 * The parts of the app sidebar in a box. The app uses one `SidebarProvider`
 * around the whole page; this box holds a second one so the parts show here.
 */
export function SidebarShowcase() {
  return (
    <Showcase
      id="sidebar"
      title="Sidebar"
      source="components/ui/sidebar.tsx"
      description="Use the sidebar for app navigation. On a phone it opens in a sheet from a trigger."
    >
      <SidebarProvider className="relative h-[30rem] min-h-0 overflow-hidden rounded-lg border">
        <Sidebar collapsible="icon" className="absolute h-full">
          <SidebarHeader>
            <SidebarMenu>
              <SidebarMenuItem>
                <SidebarMenuButton size="lg" render={<a href="#sidebar" />}>
                  <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-primary text-sm font-semibold text-primary-foreground">
                    N
                  </span>
                  <span className="truncate font-semibold">Northwind</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            </SidebarMenu>
            <SidebarInput placeholder="Search" aria-label="Search" />
          </SidebarHeader>
          <SidebarContent>
            <SidebarGroup>
              <SidebarGroupLabel>Sales</SidebarGroupLabel>
              <SidebarGroupAction title="New deal">
                <PlusIcon />
                <span className="sr-only">New deal</span>
              </SidebarGroupAction>
              <SidebarGroupContent>
                <SidebarMenu>
                  {NAV.map((item) => (
                    <SidebarMenuItem key={item.label}>
                      <SidebarMenuButton
                        isActive={item.active}
                        tooltip={item.label}
                        render={<a href="#sidebar" />}
                      >
                        {item.icon}
                        <span>{item.label}</span>
                      </SidebarMenuButton>
                      {item.count ? <SidebarMenuBadge>{item.count}</SidebarMenuBadge> : null}
                    </SidebarMenuItem>
                  ))}
                  <SidebarMenuItem>
                    <SidebarMenuButton tooltip="Reports" render={<a href="#sidebar" />}>
                      <BarChart3Icon />
                      <span>Reports</span>
                    </SidebarMenuButton>
                    <SidebarMenuAction showOnHover aria-label="Report actions">
                      <MoreHorizontalIcon />
                    </SidebarMenuAction>
                    <SidebarMenuSub>
                      <SidebarMenuSubItem>
                        <SidebarMenuSubButton render={<a href="#sidebar" />} isActive>
                          Revenue
                        </SidebarMenuSubButton>
                      </SidebarMenuSubItem>
                      <SidebarMenuSubItem>
                        <SidebarMenuSubButton render={<a href="#sidebar" />}>Pipeline</SidebarMenuSubButton>
                      </SidebarMenuSubItem>
                    </SidebarMenuSub>
                  </SidebarMenuItem>
                </SidebarMenu>
              </SidebarGroupContent>
            </SidebarGroup>
          </SidebarContent>
          <SidebarSeparator />
          <SidebarFooter>
            <SidebarMenu>
              <SidebarMenuItem>
                <SidebarMenuButton tooltip="Settings" render={<a href="#sidebar" />}>
                  <SettingsIcon />
                  <span>Settings</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            </SidebarMenu>
          </SidebarFooter>
          <SidebarRail />
        </Sidebar>
        <SidebarInset className="min-w-0">
          <header className="flex h-12 items-center gap-2 border-b px-3">
            <SidebarTrigger />
            <span className="text-sm font-medium">Deals</span>
          </header>
          <p className="p-4 text-sm text-muted-foreground">
            Select the trigger to collapse the sidebar to icons. On a phone, the trigger opens
            the sidebar in a sheet.
          </p>
        </SidebarInset>
      </SidebarProvider>
    </Showcase>
  );
}
