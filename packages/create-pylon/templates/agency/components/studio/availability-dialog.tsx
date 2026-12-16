"use client";

import { useEffect, useState, type FormEvent } from "react";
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
import { readWholeNumber } from "@/lib/studio";

export interface Availability {
  label: string;
  openSlots: number;
}

/** The open-slot count and booking window the public site shows. */
export function AvailabilityDialog({
  open,
  current,
  defaultWindow,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  current: Availability;
  /** The window the site shows when the label is empty. */
  defaultWindow: string;
  onOpenChange: (open: boolean) => void;
  onSave: (next: Availability) => Promise<void>;
}) {
  const [label, setLabel] = useState(current.label);
  const [slots, setSlots] = useState(String(current.openSlots));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setLabel(current.label);
    setSlots(String(current.openSlots));
    setError(null);
  }, [open, current.label, current.openSlots]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const openSlots = readWholeNumber(slots);
    if (openSlots === null) return setError("Enter the open slots as a whole number, such as 3.");
    setError(null);
    setSaving(true);
    try {
      await onSave({ label: label.trim(), openSlots });
      onOpenChange(false);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => (saving ? null : onOpenChange(next))}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>Edit availability</DialogTitle>
          <DialogDescription>The site shows this as the number of open project slots.</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="grid gap-6">
          <FieldGroup>
            <Field>
              <FieldLabel htmlFor="open-slots">Open slots</FieldLabel>
              <Input
                id="open-slots"
                inputMode="numeric"
                value={slots}
                className="tabular-nums"
                onChange={(event) => setSlots(event.target.value)}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="booking-window">Booking window</FieldLabel>
              <Input
                id="booking-window"
                value={label}
                placeholder={defaultWindow}
                onChange={(event) => setLabel(event.target.value)}
              />
              <FieldDescription>Leave it empty to show the next quarter a project can start in.</FieldDescription>
            </Field>
          </FieldGroup>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <DialogFooter>
            <Button type="button" variant="outline" disabled={saving} onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={saving}>
              {saving ? "Saving…" : "Save"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
