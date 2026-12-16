"use client";

import { Check, ChevronsUpDown, Plus } from "lucide-react";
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
import { Skeleton } from "@/components/ui/skeleton";
import { ProjectMark } from "@/components/task-ui";
import { roleLabel } from "@/lib/workspace";

export interface WorkspaceOption {
  id: string;
  name: string;
  role: string;
}

/**
 * The active workspace, and a menu to switch to another or create one.
 * `workspaces` is null until the list loads; `onOpen` asks for it.
 */
export function WorkspaceSwitcher({
  activeId,
  activeName,
  workspaces,
  disabled,
  onOpen,
  onSelect,
  onCreate,
}: {
  activeId: string;
  activeName: string;
  workspaces: WorkspaceOption[] | null;
  /** True in a fixture preview: the name shows, and the menu does not open. */
  disabled?: boolean;
  onOpen: () => void;
  onSelect: (id: string) => void;
  onCreate: () => void;
}) {
  const label = activeName || "Workspace";
  return (
    <DropdownMenu onOpenChange={(open) => open && onOpen()}>
      <DropdownMenuTrigger
        disabled={disabled}
        render={
          <SidebarMenuButton
            size="lg"
            aria-label={`Workspace: ${label}. Switch workspace`}
            className="bg-background shadow-xs ring-1 ring-sidebar-border data-open:bg-background"
          />
        }
      >
        <ProjectMark name={label} className="size-7" />
        <span className="grid min-w-0 flex-1 leading-tight">
          <span className="truncate text-sm font-medium text-foreground" title={label}>
            {label}
          </span>
          <span className="truncate text-xs text-muted-foreground">Workspace</span>
        </span>
        <ChevronsUpDown className="ml-auto text-muted-foreground" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-(--anchor-width) min-w-60">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Workspaces</DropdownMenuLabel>
          {workspaces === null ? (
            <div className="space-y-1.5 px-1.5 py-1" aria-label="Loading workspaces">
              <Skeleton className="h-7 w-full" />
              <Skeleton className="h-7 w-2/3" />
            </div>
          ) : (
            workspaces.map((w) => (
              <DropdownMenuItem key={w.id} onSelect={() => w.id !== activeId && onSelect(w.id)}>
                <ProjectMark name={w.name} className="size-6 text-[10px]" />
                <span className="min-w-0 flex-1 truncate" title={w.name}>
                  {w.name}
                </span>
                {w.id === activeId ? (
                  <Check aria-label="Active workspace" />
                ) : (
                  <span className="text-xs text-muted-foreground">{roleLabel(w.role)}</span>
                )}
              </DropdownMenuItem>
            ))
          )}
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={onCreate}>
          <Plus />
          New workspace
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
