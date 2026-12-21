"use client";

import { Archive, ArchiveRestore, ArrowLeftRight, MoreHorizontal, Pencil } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

/**
 * The menu of a product: record a movement, edit, and archive or restore.
 * Archive asks first: `onArchive` opens `ArchiveProductDialog`, which the page
 * holds, so the question stays open if the row leaves the list.
 */
export function ProductActions({
  name,
  archived,
  onRecordMovement,
  onEdit,
  onArchive,
  onRestore,
}: {
  name: string;
  archived: boolean;
  onRecordMovement: () => void;
  onEdit: () => void;
  onArchive: () => void;
  onRestore: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${name}`} />}
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-48">
        {archived ? null : (
          <DropdownMenuItem onSelect={onRecordMovement}>
            <ArrowLeftRight />
            Record a movement
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={onEdit}>
          <Pencil />
          Edit product
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        {archived ? (
          <DropdownMenuItem onSelect={onRestore}>
            <ArchiveRestore />
            Restore product
          </DropdownMenuItem>
        ) : (
          <DropdownMenuItem variant="destructive" onSelect={onArchive}>
            <Archive />
            Archive product
          </DropdownMenuItem>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
