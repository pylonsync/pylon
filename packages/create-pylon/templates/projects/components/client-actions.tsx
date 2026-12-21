"use client";

import { FolderPlus, MoreHorizontal, Pencil } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

/** The menu of a client: edit it, or start a project for it. */
export function ClientActions({
  name,
  onEdit,
  onNewProject,
}: {
  name: string;
  onEdit: () => void;
  onNewProject: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${name}`} />}
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-48">
        <DropdownMenuItem onSelect={onNewProject}>
          <FolderPlus />
          New project
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={onEdit}>
          <Pencil />
          Edit client
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
