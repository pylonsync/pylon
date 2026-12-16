"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { MovementForm, type MovementDraft } from "@/components/movement-form";
import type { PickerProduct } from "@/components/product-picker";

export type { MovementDraft };

/**
 * Record a movement, in a dialog. The form unmounts when the dialog closes,
 * so each open starts empty, with `defaultProductId` chosen when it is given.
 */
export function MovementDialog({
  open,
  products,
  currentLevel,
  defaultProductId,
  onOpenChange,
  onRecord,
}: {
  open: boolean;
  products: PickerProduct[];
  currentLevel: (productId: string) => number;
  defaultProductId?: string;
  onOpenChange: (open: boolean) => void;
  onRecord: (draft: MovementDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Record a movement</DialogTitle>
          <DialogDescription>
            Type a positive number. The reason sets the direction.
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <MovementForm
            products={products}
            currentLevel={currentLevel}
            defaultProductId={defaultProductId}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onRecord(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
