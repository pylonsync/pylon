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
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { OptionSelect, type Option } from "@/components/option-select";

export interface FieldSpec {
  name: string;
  label: string;
  type?: "text" | "email" | "tel";
  placeholder?: string;
  required?: boolean;
  /** Shows a select in place of a text input. */
  options?: Option[];
}

/**
 * A create or edit form built from a field list. A record with a few text
 * fields, such as a client, uses it.
 */
export function RecordForm({
  fields,
  initial,
  submitLabel,
  onSubmit,
  onCancel,
}: {
  fields: FieldSpec[];
  /** The saved values, for an edit. */
  initial?: Record<string, string>;
  submitLabel: string;
  onSubmit: (values: Record<string, string>) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [values, setValues] = useState<Record<string, string>>(initial ?? {});
  const [busy, setBusy] = useState(false);
  const set = (name: string, value: string) => setValues((v) => ({ ...v, [name]: value }));

  const missing = fields.some((field) => field.required && !(values[field.name] ?? "").trim());
  const canSubmit = !missing && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      const trimmed: Record<string, string> = {};
      for (const [key, value] of Object.entries(values)) {
        const clean = value.trim();
        if (clean) trimmed[key] = clean;
      }
      await onSubmit(trimmed);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        {fields.map((field, index) => {
          const id = `record-${field.name}`;
          return (
            <Field key={field.name}>
              <FieldLabel htmlFor={id}>{field.label}</FieldLabel>
              {field.options ? (
                <OptionSelect
                  id={id}
                  value={values[field.name] ?? ""}
                  placeholder="None"
                  clearLabel={field.required ? undefined : `Clear ${field.label.toLowerCase()}`}
                  options={field.options}
                  onValueChange={(value) => set(field.name, value)}
                />
              ) : (
                <Input
                  id={id}
                  autoFocus={index === 0}
                  required={field.required}
                  type={field.type ?? "text"}
                  placeholder={field.placeholder}
                  value={values[field.name] ?? ""}
                  onChange={(event) => set(field.name, event.target.value)}
                />
              )}
            </Field>
          );
        })}
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Saving…" : submitLabel}
        </Button>
      </div>
    </form>
  );
}

/**
 * `RecordForm` in a dialog. Each open starts from `initial`, or with empty
 * fields.
 */
export function RecordDialog({
  open,
  title,
  description,
  fields,
  initial,
  submitLabel,
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  title: string;
  description?: string;
  fields: FieldSpec[];
  initial?: Record<string, string>;
  submitLabel: string;
  onOpenChange: (open: boolean) => void;
  onCreate: (values: Record<string, string>) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {description ? <DialogDescription>{description}</DialogDescription> : null}
        </DialogHeader>
        {open ? (
          <RecordForm
            fields={fields}
            initial={initial}
            submitLabel={submitLabel}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (values) => {
              await onCreate(values);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
