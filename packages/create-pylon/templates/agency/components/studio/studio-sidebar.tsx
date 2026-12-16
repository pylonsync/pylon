"use client";

import { Link } from "@pylonsync/react";
import { ArrowUpRight, ChevronsUpDown, LogOut } from "lucide-react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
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
  useSidebar,
} from "@/components/ui/sidebar";
import { NAV, type Section } from "./nav";

export interface StudioSidebarProps {
  studioName: string;
  email: string;
  section: Section;
  /** The number beside a nav link, such as new leads. Omit a key for none. */
  counts?: Partial<Record<Section, number>>;
  onSignOut: () => void;
}

/** The back-office navigation, a link to the public site, and the account menu. */
export function StudioSidebar({ studioName, email, section, counts, onSignOut }: StudioSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();
  const closeOnPhone = () => {
    if (isMobile) setOpenMobile(false);
  };
  const initial = (email.trim()[0] || "?").toUpperCase();

  return (
    <Sidebar>
      <SidebarHeader>
        <Link href="/dashboard" className="flex h-10 items-center px-2 font-display text-2xl leading-none text-ink">
          {studioName}
        </Link>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu aria-label="Back office">
              {NAV.map((item) => {
                const current = item.section === section;
                const count = counts?.[item.section];
                return (
                  <SidebarMenuItem key={item.section}>
                    <SidebarMenuButton
                      isActive={current}
                      render={
                        <Link href={item.href} onClick={closeOnPhone} aria-current={current ? "page" : undefined} />
                      }
                    >
                      <item.icon />
                      <span>{item.label}</span>
                    </SidebarMenuButton>
                    {count ? <SidebarMenuBadge className="tabular-nums">{count}</SidebarMenuBadge> : null}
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
            <SidebarMenuButton className="text-muted-foreground" render={<Link href="/" />}>
              <ArrowUpRight />
              <span>View site</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
          <SidebarMenuItem>
            <DropdownMenu>
              <DropdownMenuTrigger render={<SidebarMenuButton size="lg" aria-label="Account" />}>
                <Avatar size="sm">
                  <AvatarFallback className="text-xs font-medium">{initial}</AvatarFallback>
                </Avatar>
                <span className="min-w-0 flex-1 truncate text-left">{email || "Signed in"}</span>
                <ChevronsUpDown className="ml-auto" />
              </DropdownMenuTrigger>
              <DropdownMenuContent side={isMobile ? "top" : "right"} align="end" className="w-60">
                <DropdownMenuGroup>
                  <DropdownMenuLabel className="truncate">{email || "Signed in"}</DropdownMenuLabel>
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
    </Sidebar>
  );
}
