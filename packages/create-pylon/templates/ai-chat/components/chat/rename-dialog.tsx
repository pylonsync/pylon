"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

const MAX_TITLE = 80;

/**
 * Renames a chat. `onSave` gets the trimmed title and throws to show an
 * error; the dialog closes when it resolves. It cannot be dismissed while a
 * save runs, so a late save never closes a later edit.
 */
export function RenameDialog({
  open,
  onOpenChange,
  title,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  onSave: (title: string) => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <Dialog open={open} onOpenChange={(next) => !pending && onOpenChange(next)}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Rename chat</DialogTitle>
          <DialogDescription>The title shows in the chat list.</DialogDescription>
        </DialogHeader>
        {open ? (
          <RenameForm
            title={title}
            onSave={onSave}
            pending={pending}
            onPendingChange={setPending}
            onDone={() => onOpenChange(false)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function RenameForm({
  title,
  onSave,
  pending,
  onPendingChange: setPending,
  onDone,
}: {
  title: string;
  onSave: (title: string) => Promise<void>;
  pending: boolean;
  onPendingChange: (pending: boolean) => void;
  onDone: () => void;
}) {
  const [draft, setDraft] = useState(title);
  const [error, setError] = useState<string | null>(null);
  const next = draft.trim();

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!next || next === title) return;
    setPending(true);
    setError(null);
    try {
      await onSave(next);
      setPending(false);
      onDone();
    } catch (err) {
      setError(err instanceof Error ? err.message : "The title did not save.");
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-4">
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor="chat-title">Title</FieldLabel>
        <Input
          id="chat-title"
          autoFocus
          value={draft}
          maxLength={MAX_TITLE}
          onChange={(e) => setDraft(e.target.value)}
          aria-invalid={error ? true : undefined}
        />
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
      <DialogFooter>
        <DialogClose render={<Button type="button" variant="outline" disabled={pending} />}>Cancel</DialogClose>
        <Button type="submit" disabled={pending || !next || next === title}>
          {pending ? "Saving…" : "Save"}
        </Button>
      </DialogFooter>
    </form>
  );
}
