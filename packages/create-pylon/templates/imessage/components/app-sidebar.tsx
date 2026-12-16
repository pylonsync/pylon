"use client";

import { Link } from "@pylonsync/react";
import { ChevronsUpDown, LogOut, MessageCircle, Settings2, UserRound, Users } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuBadge,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarRail,
  useSidebar,
} from "@/components/ui/sidebar";
import { AppMark } from "@/components/app-mark";

export type View = "messages" | "contacts" | "setup";

const NAV: { view: View; href: string; label: string; icon: typeof MessageCircle }[] = [
  { view: "messages", href: "/", label: "Messages", icon: MessageCircle },
  { view: "contacts", href: "/contacts", label: "Allowlist", icon: Users },
  { view: "setup", href: "/setup", label: "Setup", icon: Settings2 },
];

export interface AppSidebarProps {
  view: View;
  /** The number beside each link, such as setup problems. Zero shows none. */
  counts: Partial<Record<View, number>>;
  onSignOut: () => void;
}

/**
 * The section links and the owner's account. It folds to icons on a desktop
 * (⌘B) and opens in a sheet on a phone.
 */
export function AppSidebar({ view, counts, onSignOut }: AppSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();
  const closeOnPhone = () => {
    if (isMobile) setOpenMobile(false);
  };

  return (
    <Sidebar collapsible="icon">
      <SidebarHeader>
        <div className="flex h-10 items-center gap-2.5 px-1 group-data-[collapsible=icon]:px-0">
          <AppMark className="size-8 rounded-[0.6rem]" />
          <span className="truncate text-[15px] font-semibold tracking-[-0.01em] group-data-[collapsible=icon]:hidden">
            Assistant
          </span>
        </div>
      </SidebarHeader>

      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu aria-label="Sections">
              {NAV.map(({ view: v, href, label, icon: Icon }) => {
                const active = v === view;
                const count = counts[v] ?? 0;
                return (
                  <SidebarMenuItem key={v}>
                    <SidebarMenuButton
                      isActive={active}
                      tooltip={label}
                      render={
                        <Link href={href} onClick={closeOnPhone} aria-current={active ? "page" : undefined} />
                      }
                    >
                      <Icon />
                      <span>{label}</span>
                    </SidebarMenuButton>
                    {count > 0 ? <SidebarMenuBadge>{count}</SidebarMenuBadge> : null}
                  </SidebarMenuItem>
                );
              })}
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>

      <SidebarFooter>
        <SidebarMenu>
          <SidebarMenuItem>
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <SidebarMenuButton size="lg" aria-label="Account" tooltip="Account">
                    <span className="flex size-8 shrink-0 items-center justify-center rounded-full bg-sidebar-accent">
                      <UserRound />
                    </span>
                    <span className="grid min-w-0 flex-1 leading-tight">
                      <span className="truncate text-[13px] font-medium">Owner</span>
                      <span className="truncate text-[12px] text-muted-foreground">Signed in</span>
                    </span>
                    <ChevronsUpDown className="ml-auto text-muted-foreground" />
                  </SidebarMenuButton>
                }
              />
              <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-56">
                <DropdownMenuGroup>
                  <DropdownMenuLabel>Signed in as the owner</DropdownMenuLabel>
                </DropdownMenuGroup>
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={onSignOut}>
                  <LogOut />
                  Sign out
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
      <SidebarRail />
    </Sidebar>
  );
}
