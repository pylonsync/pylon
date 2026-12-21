"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { RequestDraft } from "@/lib/requests";
import { RequestForm } from "./request-form";

/**
 * The dialog to file a request, or to change one ("edit" with `initial`).
 * The form mounts when the dialog opens, so it starts from `initial` each
 * time.
 */
export function RequestDialog({
  mode,
  open,
  initial,
  onOpenChange,
  onSubmit,
}: {
  mode: "new" | "edit";
  open: boolean;
  /** The saved request, when the dialog edits one. */
  initial?: RequestDraft;
  onOpenChange: (open: boolean) => void;
  /** Rejects when the server refuses; the dialog stays open with the error. */
  onSubmit: (draft: RequestDraft) => Promise<void>;
}) {
  const editing = mode === "edit";
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{editing ? "Edit request" : "New request"}</DialogTitle>
          <DialogDescription>
            {editing
              ? "You can change a request until an admin decides it."
              : "An admin approves or rejects the request. You see the decision here."}
          </DialogDescription>
        </DialogHeader>
        {open && (!editing || initial) ? (
          <RequestForm
            initial={initial}
            submitLabel={editing ? "Save changes" : "File request"}
            pendingLabel={editing ? "Saving…" : "Filing…"}
            onSubmit={onSubmit}
            onCancel={() => onOpenChange(false)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
