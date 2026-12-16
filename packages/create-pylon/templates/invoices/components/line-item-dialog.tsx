"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LineItemForm, type LineDraft } from "@/components/line-item-form";

/**
 * Add a line, or edit one when `line` is set. The form unmounts when the
 * dialog closes, so each open starts from `line` or from empty fields.
 */
export function LineItemDialog({
  open,
  line,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  line?: LineDraft | null;
  onOpenChange: (open: boolean) => void;
  onSave: (draft: LineDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{line ? "Edit line" : "Add a line"}</DialogTitle>
          <DialogDescription>
            Quantity accepts decimals, such as 1.5 for an hour and a half.
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <LineItemForm
            initial={line ?? undefined}
            submitLabel={line ? "Save line" : "Add line"}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onSave(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
