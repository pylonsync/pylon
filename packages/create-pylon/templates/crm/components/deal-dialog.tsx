"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { DealForm, type DealDraft } from "@/components/deal-form";

export type { DealDraft };

/**
 * New deal, in a dialog. The form unmounts when the dialog closes, so each
 * open starts with an empty draft.
 */
export function DealDialog({
  open,
  companies,
  defaultStage = "lead",
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  companies: Array<{ id: string; name: string }>;
  defaultStage?: string;
  onOpenChange: (open: boolean) => void;
  onCreate: (draft: DealDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>New deal</DialogTitle>
          <DialogDescription>The deal goes on the board in the stage you pick.</DialogDescription>
        </DialogHeader>
        {open ? (
          <DealForm
            companies={companies}
            defaultStage={defaultStage}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onCreate(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
