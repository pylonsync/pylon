"use client";

import { Link } from "@pylonsync/react";
import { ChevronsUpDown, LogOut, Search } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Kbd } from "@/components/ui/kbd";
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
import { BRAND } from "@/lib/brand";
import { NAV } from "@/components/nav";
import { PersonAvatar } from "@/components/person-avatar";
import { BrandMark } from "@/components/brand-mark";

/** True when `href` is the section `pathname` belongs to. */
export function isActive(href: string, pathname: string): boolean {
  if (href === "/") return pathname === "/";
  return pathname === href || pathname.startsWith(`${href}/`);
}

export interface AppSidebarProps {
  user: { name: string; email: string };
  pathname: string;
  /** The number beside each nav link, keyed by href. Omit a key for none. */
  counts?: Record<string, number>;
  onOpenCommand: () => void;
  onSignOut: () => void;
}

/**
 * The navigation: brand, search, links with counts, and the signed-in
 * person. On a phone the kit's `Sidebar` shows it in a sheet.
 */
export function AppSidebar({
  user,
  pathname,
  counts,
  onOpenCommand,
  onSignOut,
}: AppSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();
  // A chosen link closes the phone sheet.
  const closeOnPhone = () => {
    if (isMobile) setOpenMobile(false);
  };

  return (
    <Sidebar>
      <SidebarHeader>
        <div className="flex h-9 items-center gap-2.5 px-2">
          <BrandMark />
          <span className="truncate text-sm font-semibold">{BRAND.name}</span>
        </div>
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton
              onClick={() => {
                closeOnPhone();
                onOpenCommand();
              }}
              className="text-muted-foreground"
            >
              <Search />
              <span>Search</span>
              <Kbd className="ml-auto max-md:hidden">⌘K</Kbd>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>

      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu aria-label="Main">
              {NAV.map((item) => {
                const active = isActive(item.href, pathname);
                const count = counts?.[item.href];
                return (
                  <SidebarMenuItem key={item.href}>
                    <SidebarMenuButton
                      isActive={active}
                      render={
                        <Link
                          href={item.href}
                          onClick={closeOnPhone}
                          aria-current={active ? "page" : undefined}
                        />
                      }
                    >
                      {item.icon}
                      <span>{item.label}</span>
                    </SidebarMenuButton>
                    {typeof count === "number" ? (
                      <SidebarMenuBadge className="tabular">{count}</SidebarMenuBadge>
                    ) : null}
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
            <AccountMenu user={user} onSignOut={onSignOut} />
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
    </Sidebar>
  );
}

function AccountMenu({
  user,
  onSignOut,
}: Pick<AppSidebarProps, "user" | "onSignOut">) {
  const name = user.name || "Signed in";
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <SidebarMenuButton size="lg" aria-label="Account">
            <PersonAvatar name={user.name || user.email} />
            <span className="grid min-w-0 flex-1 leading-tight">
              <span className="truncate text-sm font-medium">{name}</span>
              <span className="truncate text-xs text-muted-foreground">{user.email}</span>
            </span>
            <ChevronsUpDown className="ml-auto" />
          </SidebarMenuButton>
        }
      />
      <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-56">
        <DropdownMenuGroup>
          <DropdownMenuLabel>{user.email}</DropdownMenuLabel>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={onSignOut}>
          <LogOut />
          Sign out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
