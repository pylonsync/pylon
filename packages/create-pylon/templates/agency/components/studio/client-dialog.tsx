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
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import type { ClientRow } from "@/lib/agency";
import { CLIENT_STATUS_OPTIONS, changedFields, type ClientStatus } from "@/lib/studio";
import { useFormDraft } from "./use-form-draft";

export type ClientDraft = {
  name: string;
  company: string;
  email: string;
  phone: string;
  status: ClientStatus;
  notes: string;
};

function draftFrom(client: ClientRow | null): ClientDraft {
  const status = client?.status;
  return {
    name: client?.name ?? "",
    company: client?.company ?? "",
    email: client?.email ?? "",
    phone: client?.phone ?? "",
    status: status === "active" || status === "past" ? status : "prospect",
    notes: client?.notes ?? "",
  };
}

/** A contact. `client` null means a new one. */
export function ClientDialog({
  open,
  client,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  client: ClientRow | null;
  onOpenChange: (open: boolean) => void;
  /** `changes` holds only the fields that differ from what the dialog opened with. */
  onSave: (draft: ClientDraft, changes: Partial<ClientDraft>) => Promise<void>;
}) {
  const { initial, draft, setDraft } = useFormDraft(open, client?.id ?? null, () => draftFrom(client));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = <K extends keyof ClientDraft>(key: K, value: ClientDraft[K]) =>
    setDraft((current) => ({ ...current, [key]: value }));

  useEffect(() => {
    if (open) setError(null);
  }, [open]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!draft.name.trim()) return setError("Enter a name.");
    setSaving(true);
    setError(null);
    try {
      await onSave(draft, changedFields(initial, draft));
      onOpenChange(false);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => (saving ? null : onOpenChange(next))}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{client ? "Edit client" : "New client"}</DialogTitle>
          <DialogDescription>Only you can see clients. The public site never shows them.</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="grid gap-6">
          <FieldGroup>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field>
                <FieldLabel htmlFor="client-name">Name</FieldLabel>
                <Input
                  id="client-name"
                  value={draft.name}
                  required
                  autoFocus
                  onChange={(event) => set("name", event.target.value)}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="client-company">Company</FieldLabel>
                <Input
                  id="client-company"
                  value={draft.company}
                  onChange={(event) => set("company", event.target.value)}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="client-email">Email</FieldLabel>
                <Input
                  id="client-email"
                  type="email"
                  value={draft.email}
                  onChange={(event) => set("email", event.target.value)}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="client-phone">Phone</FieldLabel>
                <Input
                  id="client-phone"
                  type="tel"
                  value={draft.phone}
                  onChange={(event) => set("phone", event.target.value)}
                />
              </Field>
            </div>
            <Field>
              <FieldLabel htmlFor="client-status">Status</FieldLabel>
              <OptionSelect
                id="client-status"
                value={draft.status}
                options={CLIENT_STATUS_OPTIONS}
                onValueChange={(value) => {
                  if (value) set("status", value);
                }}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="client-notes">Notes</FieldLabel>
              <Textarea
                id="client-notes"
                rows={3}
                value={draft.notes}
                onChange={(event) => set("notes", event.target.value)}
              />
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
              {saving ? "Saving…" : client ? "Save" : "Add client"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
