"use client";

import { ChevronsUpDown, ExternalLink, LogOut } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { SidebarMenuButton } from "@/components/ui/sidebar";
import { PersonAvatar } from "@/components/person-avatar";

/** The signed-in person at the foot of the sidebar, with a menu to sign out. */
export function AccountMenu({
  name,
  email,
  disabled,
  onViewSite,
  onSignOut,
}: {
  name: string;
  email: string;
  /** True in a fixture preview: the menu does not open. */
  disabled?: boolean;
  onViewSite: () => void;
  onSignOut: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        disabled={disabled}
        render={<SidebarMenuButton size="lg" aria-label="Account" />}
      >
        <PersonAvatar name={name || email} />
        <span className="grid min-w-0 flex-1 leading-tight">
          <span className="truncate text-sm font-medium text-foreground" title={name}>
            {name}
          </span>
          <span className="truncate text-xs text-muted-foreground" title={email}>
            {email}
          </span>
        </span>
        <ChevronsUpDown className="ml-auto text-muted-foreground" />
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-56">
        <DropdownMenuGroup>
          <DropdownMenuLabel className="truncate">{email}</DropdownMenuLabel>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={onViewSite}>
          <ExternalLink />
          View site
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={onSignOut}>
          <LogOut />
          Sign out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
