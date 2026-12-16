"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { OptionSelect } from "@/components/option-select";
import { parseTaxRate } from "@/lib/billing";

export interface InvoiceDraft {
  /** Empty for no client yet. */
  clientId: string;
  dueInDays: number;
  /** Basis points: 875 is 8.75%. */
  taxRateBps: number;
}

const TERMS = [
  { value: "0", label: "Due on receipt" },
  { value: "7", label: "Net 7" },
  { value: "14", label: "Net 14" },
  { value: "30", label: "Net 30" },
  { value: "60", label: "Net 60" },
];

/**
 * The fields of a new draft: who it bills, when it is due, and the tax rate.
 * The server gives the draft the next number in the series. Lines are added
 * on the invoice page. `NewInvoiceDialog` shows it; a test renders it alone.
 */
export function InvoiceForm({
  clients,
  onSubmit,
  onCancel,
}: {
  clients: Array<{ id: string; name: string }>;
  onSubmit: (draft: InvoiceDraft) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [clientId, setClientId] = useState("");
  const [terms, setTerms] = useState("30");
  const [tax, setTax] = useState("");
  const [busy, setBusy] = useState(false);

  const taxRateBps = parseTaxRate(tax);
  const canSubmit = taxRateBps !== null && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      await onSubmit({ clientId, dueInDays: Number(terms), taxRateBps: taxRateBps as number });
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="invoice-client">Client</FieldLabel>
          <OptionSelect
            id="invoice-client"
            value={clientId}
            placeholder="No client"
            clearLabel="Clear client"
            options={clients.map((client) => ({ value: client.id, label: client.name }))}
            onValueChange={setClientId}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field>
            <FieldLabel htmlFor="invoice-terms">Payment terms</FieldLabel>
            <OptionSelect
              id="invoice-terms"
              value={terms}
              options={TERMS}
              onValueChange={(next) => setTerms(next || "30")}
            />
          </Field>
          <Field data-invalid={taxRateBps === null || undefined}>
            <FieldLabel htmlFor="invoice-tax">Tax rate</FieldLabel>
            <InputGroup>
              <InputGroupInput
                id="invoice-tax"
                inputMode="decimal"
                className="tabular text-right"
                placeholder="0"
                aria-invalid={taxRateBps === null || undefined}
                value={tax}
                onChange={(event) => setTax(event.target.value)}
              />
              <InputGroupAddon align="inline-end">
                <InputGroupText>%</InputGroupText>
              </InputGroupAddon>
            </InputGroup>
            {taxRateBps === null ? <FieldError>Enter a rate from 0 to 100.</FieldError> : null}
          </Field>
        </div>
        <FieldDescription>The due date counts from today.</FieldDescription>
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Creating…" : "Create draft"}
        </Button>
      </div>
    </form>
  );
}
