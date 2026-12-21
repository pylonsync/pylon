"use client";

import { useEffect, useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import type { ClientRow, InvoiceRow, ProjectRow } from "@/lib/agency";
import {
  INVOICE_STATUS_OPTIONS,
  changedFields,
  clientLabel,
  initialItems,
  invoiceFieldsFrom,
  itemsToSave,
  lineItemsProblem,
  type InvoiceDraft,
  type InvoiceFields,
  type ItemDraft,
} from "@/lib/studio";
import { LineItemsEditor } from "./line-items-editor";
import { useFormDraft } from "./use-form-draft";

export type { InvoiceDraft };

/** An invoice: who it bills, its lines, and its dates. `invoice` null means a new one. */
export function InvoiceSheet({
  open,
  invoice,
  clients,
  projects,
  nextNumber,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  invoice: InvoiceRow | null;
  clients: ClientRow[];
  projects: ProjectRow[];
  nextNumber: string;
  onOpenChange: (open: boolean) => void;
  /** `changes` holds only the fields that differ from what the sheet opened with. */
  onSave: (draft: InvoiceDraft, changes: Partial<InvoiceDraft>) => Promise<void>;
}) {
  const { initial, draft, setDraft } = useFormDraft(open, invoice?.id ?? null, () => ({
    fields: invoiceFieldsFrom(invoice, clients, nextNumber),
    items: initialItems(invoice),
  }));
  const { fields, items } = draft;
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = <K extends keyof InvoiceFields>(key: K, value: InvoiceFields[K]) =>
    setDraft((current) => ({ ...current, fields: { ...current.fields, [key]: value } }));
  const setItems = (next: ItemDraft[]) => setDraft((current) => ({ ...current, items: next }));

  useEffect(() => {
    if (open) setError(null);
  }, [open]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!fields.clientId) return setError("Choose a client.");
    if (!fields.number.trim()) return setError("Enter an invoice number.");
    const problem = lineItemsProblem(items);
    if (problem) return setError(problem);
    setSaving(true);
    setError(null);
    try {
      const lineItems = itemsToSave(items);
      const changes: Partial<InvoiceDraft> = changedFields(initial.fields, fields);
      if (JSON.stringify(lineItems) !== JSON.stringify(itemsToSave(initial.items))) changes.lineItems = lineItems;
      await onSave({ ...fields, lineItems }, changes);
      onOpenChange(false);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setSaving(false);
    }
  }

  const noClients = clients.length === 0;

  return (
    <Sheet open={open} onOpenChange={(next) => (saving ? null : onOpenChange(next))}>
      <SheetContent className="w-full gap-0 sm:max-w-xl">
        <SheetHeader className="border-b">
          <SheetTitle className="[overflow-wrap:anywhere]">{invoice ? `Edit ${invoice.number}` : "New invoice"}</SheetTitle>
          <SheetDescription>The total is the sum of the lines.</SheetDescription>
        </SheetHeader>
        <form onSubmit={submit} className="flex min-h-0 flex-1 flex-col">
          <div className="flex-1 overflow-y-auto p-4">
            <FieldGroup>
              {noClients ? (
                <Alert>
                  <AlertDescription>Add a client first. An invoice needs a client to bill.</AlertDescription>
                </Alert>
              ) : null}
              <div className="grid gap-4 sm:grid-cols-[9rem_minmax(0,1fr)]">
                <Field>
                  <FieldLabel htmlFor="invoice-number">Number</FieldLabel>
                  <Input
                    id="invoice-number"
                    value={fields.number}
                    required
                    className="font-mono"
                    onChange={(event) => set("number", event.target.value)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="invoice-client">Client</FieldLabel>
                  <OptionSelect
                    id="invoice-client"
                    value={fields.clientId}
                    placeholder={noClients ? "No clients yet" : "Choose a client"}
                    options={clients.map((client) => ({ value: client.id, label: clientLabel(client) }))}
                    className="min-w-0"
                    onValueChange={(value) => set("clientId", value)}
                  />
                </Field>
              </div>
              <FieldSet>
                <FieldLegend variant="label">Lines</FieldLegend>
                <LineItemsEditor items={items} onChange={setItems} />
              </FieldSet>
              <Field>
                <FieldLabel htmlFor="invoice-project">Project</FieldLabel>
                <OptionSelect
                  id="invoice-project"
                  value={fields.projectId}
                  placeholder="No project"
                  options={projects.map((project) => ({ value: project.id, label: project.title }))}
                  clearLabel="Clear the project"
                  onValueChange={(value) => set("projectId", value)}
                />
              </Field>
              <div className="grid gap-4 sm:grid-cols-3">
                <Field>
                  <FieldLabel htmlFor="invoice-status">Status</FieldLabel>
                  <OptionSelect
                    id="invoice-status"
                    value={fields.status}
                    options={INVOICE_STATUS_OPTIONS}
                    onValueChange={(value) => {
                      if (value) set("status", value);
                    }}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="invoice-issued">Issued</FieldLabel>
                  <Input
                    id="invoice-issued"
                    type="date"
                    value={fields.issuedAt}
                    onChange={(event) => set("issuedAt", event.target.value)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="invoice-due">Due</FieldLabel>
                  <Input
                    id="invoice-due"
                    type="date"
                    value={fields.dueAt}
                    onChange={(event) => set("dueAt", event.target.value)}
                  />
                </Field>
              </div>
              <Field>
                <FieldLabel htmlFor="invoice-notes">Notes</FieldLabel>
                <Textarea
                  id="invoice-notes"
                  rows={3}
                  value={fields.notes}
                  onChange={(event) => set("notes", event.target.value)}
                />
              </Field>
              {error ? (
                <Alert variant="destructive">
                  <AlertDescription>{error}</AlertDescription>
                </Alert>
              ) : null}
            </FieldGroup>
          </div>
          <SheetFooter className="flex-row justify-end border-t">
            <Button type="button" variant="outline" disabled={saving} onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={saving || noClients}>
              {saving ? "Saving…" : invoice ? "Save" : "Add invoice"}
            </Button>
          </SheetFooter>
        </form>
      </SheetContent>
    </Sheet>
  );
}
