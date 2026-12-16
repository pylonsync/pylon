"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import { LIMITS } from "@/lib/requests";

/** Reject a request with a note that tells the requester why. */
export function RejectDialog({
  title,
  onOpenChange,
  onReject,
}: {
  /** The title of the request to reject, or null when the dialog is closed. */
  title: string | null;
  onOpenChange: (open: boolean) => void;
  /** Rejects when the server refuses; the dialog stays open with the error. */
  onReject: (note: string) => Promise<void>;
}) {
  return (
    <Dialog open={title !== null} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Reject this request?</DialogTitle>
          <DialogDescription className="[overflow-wrap:anywhere]">{title}</DialogDescription>
        </DialogHeader>
        {title !== null ? <RejectForm onReject={onReject} onCancel={() => onOpenChange(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function RejectForm({
  onReject,
  onCancel,
}: {
  onReject: (note: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!note.trim()) {
      setError("Enter a note that tells the requester why.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onReject(note.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : "The request was not rejected. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor="reject-note">Note to the requester</FieldLabel>
        <Textarea
          id="reject-note"
          autoFocus
          rows={3}
          maxLength={LIMITS.note}
          placeholder="Why the request is rejected, and what to do instead"
          aria-invalid={error ? true : undefined}
          value={note}
          onChange={(event) => {
            setNote(event.target.value);
            setError(null);
          }}
        />
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" variant="destructive" disabled={busy}>
          {busy ? "Rejecting…" : "Reject"}
        </Button>
      </div>
    </form>
  );
}
