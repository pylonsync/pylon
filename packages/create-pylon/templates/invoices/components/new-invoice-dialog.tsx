"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { InvoiceForm, type InvoiceDraft } from "@/components/invoice-form";

export type { InvoiceDraft };

/**
 * New draft invoice. The form unmounts when the dialog closes, so each open
 * starts with empty fields.
 */
export function NewInvoiceDialog({
  open,
  clients,
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  clients: Array<{ id: string; name: string }>;
  onOpenChange: (open: boolean) => void;
  onCreate: (draft: InvoiceDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>New invoice</DialogTitle>
          <DialogDescription>The invoice starts as a draft with the next number. Add its lines next.</DialogDescription>
        </DialogHeader>
        {open ? (
          <InvoiceForm
            clients={clients}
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
