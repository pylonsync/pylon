"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { TicketForm, type TicketDraft } from "@/components/ticket-form";

export type { TicketDraft };

/**
 * Open a ticket for a customer, such as after a phone call. The form unmounts
 * when the dialog closes, so each open starts with an empty draft.
 */
export function NewTicketDialog({
  open,
  customers,
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  customers: Array<{ id: string; name: string }>;
  onOpenChange: (open: boolean) => void;
  onCreate: (draft: TicketDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>New ticket</DialogTitle>
          <DialogDescription>The ticket goes in the queue as open. The SLA clock starts now.</DialogDescription>
        </DialogHeader>
        {open ? (
          <TicketForm
            customers={customers}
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
