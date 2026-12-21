"use client";

import { useRef, useState } from "react";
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

/** The product that the archive question is about. */
export interface ArchiveTarget {
  id: string;
  name: string;
}

/**
 * Ask before a product is archived. The page holds `target`, not the row, so
 * the question stays open if the row leaves the list while the archive runs,
 * and stays open with the error when the archive fails. The title shows the
 * product's live name, so a rename from a teammate shows at once. The name in
 * `target` is the fallback when the row is gone.
 */
export function ArchiveProductDialog({
  target,
  nameOf,
  onTargetChange,
  onArchive,
}: {
  /** The product to archive, or null when the dialog is closed. */
  target: ArchiveTarget | null;
  /** The live name of a product, or undefined when its row is gone. */
  nameOf: (productId: string) => string | undefined;
  onTargetChange: (target: ArchiveTarget | null) => void;
  /** Rejects when the archive fails. */
  onArchive: (productId: string) => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  const latest = useRef(target);
  latest.current = target;
  // The last target stays on screen while the dialog closes.
  const [shown, setShown] = useState<ArchiveTarget | null>(target);
  if (target && target !== shown) setShown(target);

  async function archive(current: ArchiveTarget) {
    setPending(true);
    try {
      await onArchive(current.id);
      // Close only if the dialog still asks about this product.
      if (latest.current?.id === current.id) onTargetChange(null);
    } catch {
      // The dialog stays open. The caller shows the error.
    } finally {
      setPending(false);
    }
  }

  return (
    <AlertDialog
      open={target !== null}
      onOpenChange={(open) => {
        if (!open && !pending) onTargetChange(null);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="[overflow-wrap:anywhere]">
            Archive {shown ? (nameOf(shown.id) ?? shown.name) : ""}?
          </AlertDialogTitle>
          <AlertDialogDescription>
            The product leaves the stock list and the totals. Its movements stay in the ledger.
            You can restore it from the Archived tab.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={pending || target === null}
            onClick={() => {
              if (target) void archive(target);
            }}
          >
            {pending ? "Archiving…" : "Archive"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
