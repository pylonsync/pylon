"use client";

import { useState } from "react";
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

/**
 * Asks before a rejection. A rejected submission stays in the Rejected tab and
 * cannot be published later. The dialog stays open until `onReject` finishes,
 * and stays open if it throws.
 */
export function RejectDialog({
  name,
  onOpenChange,
  onReject,
}: {
  /** The submission's name, or null for a closed dialog. */
  name: string | null;
  onOpenChange: (open: boolean) => void;
  onReject: () => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog open={name !== null} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="[overflow-wrap:anywhere]">Reject {name}?</AlertDialogTitle>
          <AlertDialogDescription>
            The submission moves to Rejected. It does not go into the directory, and you cannot
            approve it later.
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
                await onReject();
                onOpenChange(false);
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? "Rejecting…" : "Reject"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
