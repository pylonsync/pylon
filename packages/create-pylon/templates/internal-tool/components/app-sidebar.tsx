"use client";

import type React from "react";
import { Link } from "@pylonsync/react";
import { ChevronsUpDown, LogOut, Monitor, Moon, Search, Sun } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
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
import type { Theme } from "@/lib/theme";
import { NAV } from "@/components/nav";
import { PersonAvatar } from "@/components/person-avatar";
import { BrandMark } from "@/components/brand-mark";

/** True when `href` is the section `pathname` belongs to. */
export function isActive(href: string, pathname: string): boolean {
  if (href === "/") return pathname === "/";
  return pathname === href || pathname.startsWith(`${href}/`);
}

export interface AppSidebarProps {
  /** The workspace name from the Settings page. */
  workspaceName: string;
  user: { name: string; email: string; role: string };
  pathname: string;
  /** The number beside each nav link, keyed by href. Omit a key for none. */
  counts?: Record<string, number>;
  onOpenCommand: () => void;
  onSignOut: () => void;
  /** The saved theme, or null before the browser has read it. */
  theme: Theme | null;
  onThemeChange: (theme: Theme) => void;
}

/**
 * The navigation: the workspace name, search, links with counts, and the
 * account menu. On a phone the kit's `Sidebar` shows it in a sheet.
 */
export function AppSidebar({
  workspaceName,
  user,
  pathname,
  counts,
  onOpenCommand,
  onSignOut,
  theme,
  onThemeChange,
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
          <span className="truncate text-sm font-semibold">{workspaceName}</span>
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
            <AccountMenu
              user={user}
              onSignOut={onSignOut}
              theme={theme}
              onThemeChange={onThemeChange}
            />
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
    </Sidebar>
  );
}

const THEMES: Array<{ value: Theme; label: string; icon: React.ReactNode }> = [
  { value: "light", label: "Light", icon: <Sun /> },
  { value: "dark", label: "Dark", icon: <Moon /> },
  { value: "system", label: "System", icon: <Monitor /> },
];

function AccountMenu({
  user,
  onSignOut,
  theme,
  onThemeChange,
}: Pick<AppSidebarProps, "user" | "onSignOut" | "theme" | "onThemeChange">) {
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
          <DropdownMenuLabel className="[overflow-wrap:anywhere]">
            {user.email}
            <span className="block font-normal text-muted-foreground">{user.role}</span>
          </DropdownMenuLabel>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuGroup>
          <DropdownMenuLabel>Theme</DropdownMenuLabel>
          <DropdownMenuRadioGroup
            value={theme ?? undefined}
            onValueChange={(value) => {
              const next = THEMES.find((option) => option.value === value);
              if (next) onThemeChange(next.value);
            }}
          >
            {THEMES.map((option) => (
              <DropdownMenuRadioItem key={option.value} value={option.value}>
                {option.icon}
                {option.label}
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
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
