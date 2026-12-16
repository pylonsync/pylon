"use client";

import { ChevronsUpDown, Pencil } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { SidebarMenuButton, useSidebar } from "@/components/ui/sidebar";
import { PersonAvatar } from "./person-avatar";

/** The guest's name at the foot of the sidebar, with a menu to change it. */
export function AccountMenu({ name, onRename }: { name: string; onRename: () => void }) {
  const { isMobile, setOpenMobile } = useSidebar();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <SidebarMenuButton size="lg" aria-label="Account">
            <PersonAvatar name={name} online />
            <span className="grid min-w-0 flex-1 leading-tight">
              <span className="truncate text-[14px] font-medium">{name}</span>
              <span className="truncate text-[12px] text-sidebar-muted">Guest</span>
            </span>
            <ChevronsUpDown className="ml-auto text-sidebar-muted" />
          </SidebarMenuButton>
        }
      />
      <DropdownMenuContent side="top" align="start" className="w-(--anchor-width) min-w-56">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Signed in as a guest</DropdownMenuLabel>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          onSelect={() => {
            if (isMobile) setOpenMobile(false);
            onRename();
          }}
        >
          <Pencil />
          Change name
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
