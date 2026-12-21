"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { formatHandle } from "@/lib/handles";

/** Sets the name the dashboard and the assistant use for a contact. */
export function RenameContactDialog({
  open,
  onOpenChange,
  currentName,
  handle,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  currentName: string;
  handle: string;
  onSave: (name: string) => Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>{currentName ? "Change name" : "Add a name"}</DialogTitle>
          <DialogDescription>The name for {formatHandle(handle)} in this dashboard.</DialogDescription>
        </DialogHeader>
        {open ? (
          <RenameForm
            currentName={currentName}
            onCancel={() => onOpenChange(false)}
            onSave={async (name) => {
              await onSave(name);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function RenameForm({
  currentName,
  onCancel,
  onSave,
}: {
  currentName: string;
  onCancel: () => void;
  onSave: (name: string) => Promise<void>;
}) {
  const [draft, setDraft] = useState(currentName);
  const [saving, setSaving] = useState(false);
  const clean = draft.trim();

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (saving || clean === currentName) return;
    setSaving(true);
    try {
      await onSave(clean);
    } catch {
      // The console shows the error in a toast. The dialog stays open.
    } finally {
      setSaving(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="contact-name">Name</FieldLabel>
          <Input
            id="contact-name"
            autoFocus
            value={draft}
            placeholder="Jordan Lee"
            onChange={(event) => setDraft(event.target.value)}
          />
        </Field>
      </FieldGroup>
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={saving || clean === currentName}>
          {saving ? "Saving…" : "Save"}
        </Button>
      </DialogFooter>
    </form>
  );
}
