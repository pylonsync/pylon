"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

/**
 * Adds a phone number or email to the allowlist. `onAdd` throws to show its
 * message in the dialog; the dialog closes when it resolves.
 */
export function AddContactDialog({
  open,
  onOpenChange,
  onAdd,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onAdd: (handle: string, name: string) => Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Add to the allowlist</DialogTitle>
          <DialogDescription>The assistant answers texts from this number or email.</DialogDescription>
        </DialogHeader>
        {open ? (
          <AddContactForm
            onCancel={() => onOpenChange(false)}
            onAdd={async (handle, name) => {
              await onAdd(handle, name);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function AddContactForm({
  onCancel,
  onAdd,
}: {
  onCancel: () => void;
  onAdd: (handle: string, name: string) => Promise<void>;
}) {
  const [handle, setHandle] = useState("");
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!handle.trim() || pending) return;
    setPending(true);
    setError(null);
    try {
      await onAdd(handle.trim(), name.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : "The contact was not added.");
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="contact-handle">Phone or email</FieldLabel>
          <Input
            id="contact-handle"
            autoFocus
            required
            value={handle}
            onChange={(e) => setHandle(e.target.value)}
            placeholder="+1 512 555 0100"
            autoComplete="off"
          />
          <FieldDescription>Write a phone number with its country code.</FieldDescription>
        </Field>
        <Field>
          <FieldLabel htmlFor="contact-new-name">Name</FieldLabel>
          <Input
            id="contact-new-name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="Optional"
            autoComplete="off"
          />
        </Field>
        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
      </FieldGroup>
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={pending || !handle.trim()}>
          {pending ? "Adding…" : "Add"}
        </Button>
      </DialogFooter>
    </form>
  );
}
