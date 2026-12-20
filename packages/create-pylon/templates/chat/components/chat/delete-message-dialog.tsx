"use client";

import { useEffect, useState, type Dispatch, type SetStateAction } from "react";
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
 * Asks before a message is deleted, because everyone in the channel stops
 * seeing it. `onConfirm` resolves when the server has deleted the message;
 * when it throws, the dialog stays open and the caller shows the error.
 */
export function DeleteMessageDialog({
  open,
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onConfirm: () => Promise<void>;
}) {
  const [deleting, setDeleting] = useState(false);

  return (
    <AlertDialog open={open} onOpenChange={(next) => !deleting && onOpenChange(next)}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete this message?</AlertDialogTitle>
          <AlertDialogDescription>Everyone in the channel stops seeing it. You cannot undo this.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={deleting}
            onClick={async () => {
              setDeleting(true);
              try {
                await onConfirm();
              } catch {
                // The dialog stays open. The caller shows the error.
              } finally {
                setDeleting(false);
              }
            }}
          >
            {deleting ? "Deleting…" : "Delete"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/**
 * The message the delete dialog asks about, and whether it is in `messages`.
 * When the message leaves the list (deleted elsewhere, or a resync that
 * empties the list for a moment), the target is cleared, so the dialog does
 * not come back with the row. Call it before any early return: the clearing
 * must run while the dialog is not rendered.
 */
export function useDeleteTarget(messages: readonly { id: string }[]) {
  const [target, setTarget] = useState<string | null>(null);
  const present = target !== null && messages.some((m) => m.id === target);
  const gone = target !== null && !present;
  useEffect(() => {
    if (gone) setTarget((current) => (current === target ? null : current));
  }, [gone, target]);
  return { target, setTarget, present };
}

/**
 * The delete dialog for the message in `target` (see `useDeleteTarget`). It
 * lives outside the message list, so it stays when the row moves. A new
 * dialog instance per message, so a pending delete never shows on another
 * message.
 */
export function DeleteMessageConfirm({
  target,
  present,
  onTargetChange,
  onDelete,
}: {
  target: string | null;
  /** True while the target message is in the list. */
  present: boolean;
  onTargetChange: Dispatch<SetStateAction<string | null>>;
  /** Resolves when the server has deleted the message; throws to keep the dialog open. */
  onDelete: (id: string) => Promise<void>;
}) {
  const clear = () => onTargetChange((current) => (current === target ? null : current));

  return (
    <DeleteMessageDialog
      key={target ?? "none"}
      open={target !== null && present}
      onOpenChange={(open) => {
        if (!open) clear();
      }}
      onConfirm={async () => {
        if (target === null) return;
        await onDelete(target);
        clear();
      }}
    />
  );
}
