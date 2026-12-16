"use client";

import { useState } from "react";
import { Archive, ArchiveRestore, ArrowLeftRight, MoreHorizontal, Pencil } from "lucide-react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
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
 * Archive asks first, because the product leaves the stock list and the totals.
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
  onArchive: () => Promise<void>;
  onRestore: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const [pending, setPending] = useState(false);

  return (
    <>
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
            <DropdownMenuItem variant="destructive" onSelect={() => setConfirming(true)}>
              <Archive />
              Archive product
            </DropdownMenuItem>
          )}
        </DropdownMenuContent>
      </DropdownMenu>

      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Archive {name}?</AlertDialogTitle>
            <AlertDialogDescription>
              The product leaves the stock list and the totals. Its movements stay in the ledger.
              You can restore it from the Archived tab.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={pending}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={pending}
              onClick={async () => {
                setPending(true);
                try {
                  await onArchive();
                  setConfirming(false);
                } catch {
                  // The dialog stays open. The caller shows the error.
                } finally {
                  setPending(false);
                }
              }}
            >
              {pending ? "Archiving…" : "Archive"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}
