"use client";

import { Ellipsis, Pencil, Trash2 } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { SidebarMenuAction } from "@/components/ui/sidebar";

export type ConversationAction = "rename" | "delete";

/**
 * The actions on one chat in the list. The parent shows the rename and
 * delete dialogs (ConversationDialogs), so the list renders no dialog per row.
 */
export function ConversationMenu({ title, onAction }: { title: string; onAction: (action: ConversationAction) => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<SidebarMenuAction showOnHover aria-label={`Actions for ${title}`} />}>
        <Ellipsis />
      </DropdownMenuTrigger>
      <DropdownMenuContent side="right" align="start" className="min-w-40">
        <DropdownMenuItem onSelect={() => onAction("rename")}>
          <Pencil />
          Rename
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" onSelect={() => onAction("delete")}>
          <Trash2 />
          Delete
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
