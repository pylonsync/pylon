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
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

/**
 * Edits one text value, such as a name. The dialog closes when `onSave`
 * resolves, and shows the error when it throws.
 */
export function TextFieldDialog({
  open,
  onOpenChange,
  title,
  description,
  label,
  value,
  placeholder,
  maxLength,
  autoComplete,
  submitLabel = "Save",
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description: string;
  label: string;
  value: string;
  placeholder?: string;
  maxLength?: number;
  autoComplete?: string;
  submitLabel?: string;
  onSave: (value: string) => Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        {open ? (
          <TextFieldForm
            title={title}
            description={description}
            label={label}
            value={value}
            placeholder={placeholder}
            maxLength={maxLength}
            autoComplete={autoComplete}
            submitLabel={submitLabel}
            onSave={async (next) => {
              await onSave(next);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function TextFieldForm({
  title,
  description,
  label,
  value: initial,
  placeholder,
  maxLength,
  autoComplete,
  submitLabel,
  onSave,
}: {
  title: string;
  description: string;
  label: string;
  value: string;
  placeholder?: string;
  maxLength?: number;
  autoComplete?: string;
  submitLabel: string;
  onSave: (value: string) => Promise<void>;
}) {
  const [value, setValue] = useState(initial);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const changed = value.trim().length > 0 && value.trim() !== initial.trim();

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!changed) return;
    setPending(true);
    setError(null);
    try {
      await onSave(value.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : "The change was not saved. Try again.");
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-4">
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
      </DialogHeader>
      <FieldGroup>
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="text-field-value">{label}</FieldLabel>
          <Input
            id="text-field-value"
            autoFocus
            required
            maxLength={maxLength}
            placeholder={placeholder}
            autoComplete={autoComplete}
            value={value}
            aria-invalid={error ? true : undefined}
            onChange={(event) => setValue(event.target.value)}
          />
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
      </FieldGroup>
      <DialogFooter>
        <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
        <Button type="submit" disabled={pending || !changed}>
          {pending ? "Saving…" : submitLabel}
        </Button>
      </DialogFooter>
    </form>
  );
}
