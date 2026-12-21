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
import {
  Field,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { money, parseAmount } from "@/lib/billing";

const METHODS = [
  { value: "bank", label: "Bank" },
  { value: "card", label: "Card" },
  { value: "cash", label: "Cash" },
  { value: "other", label: "Other" },
];

/**
 * The payment fields. The amount starts at the balance due, because most
 * payments settle the invoice. An amount above the balance is refused: a
 * credit is a decision, not a typo.
 */
export function PaymentForm({
  balanceCents,
  onRecord,
  onCancel,
}: {
  balanceCents: number;
  onRecord: (amountCents: number, method: string, reference: string) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [amount, setAmount] = useState((balanceCents / 100).toFixed(2));
  const [method, setMethod] = useState("bank");
  const [reference, setReference] = useState("");
  const [busy, setBusy] = useState(false);

  const parsed = parseAmount(amount);
  const tooMuch = parsed !== null && parsed > balanceCents;
  const unreadable = parsed === null && amount.trim() !== "";
  const canSubmit = parsed !== null && parsed > 0 && !tooMuch && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      await onRecord(parsed as number, method, reference.trim());
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  const invalid = tooMuch || unreadable;
  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field data-invalid={invalid || undefined}>
          <FieldLabel htmlFor="payment-amount">Amount</FieldLabel>
          <InputGroup>
            <InputGroupAddon>
              <InputGroupText>$</InputGroupText>
            </InputGroupAddon>
            <InputGroupInput
              id="payment-amount"
              autoFocus
              inputMode="decimal"
              className="tabular"
              aria-invalid={invalid || undefined}
              value={amount}
              onChange={(event) => setAmount(event.target.value)}
            />
          </InputGroup>
          {tooMuch ? (
            <FieldError>The amount is more than the balance. Enter the amount you received.</FieldError>
          ) : unreadable ? (
            <FieldError>Enter an amount, such as 250.00.</FieldError>
          ) : (
            <FieldDescription>Balance due {money(balanceCents)}</FieldDescription>
          )}
        </Field>
        <FieldSet>
          <FieldLegend variant="label">Method</FieldLegend>
          <ToggleGroup
            aria-label="Method"
            variant="outline"
            spacing={0}
            value={[method]}
            deselectable={false}
            onValueChange={(next) => next[0] && setMethod(next[0])}
            className="w-full"
          >
            {METHODS.map((option) => (
              <ToggleGroupItem key={option.value} value={option.value} className="flex-1">
                {option.label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        </FieldSet>
        <Field>
          <FieldLabel htmlFor="payment-reference">Reference</FieldLabel>
          <Input
            id="payment-reference"
            placeholder="Transfer ID or check number"
            value={reference}
            onChange={(event) => setReference(event.target.value)}
          />
        </Field>
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Recording…" : "Record payment"}
        </Button>
      </div>
    </form>
  );
}

/** `PaymentForm` in a dialog. Each open starts at the current balance. */
export function PaymentDialog({
  open,
  balanceCents,
  onOpenChange,
  onRecord,
}: {
  open: boolean;
  balanceCents: number;
  onOpenChange: (open: boolean) => void;
  onRecord: (amountCents: number, method: string, reference: string) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Record a payment</DialogTitle>
          <DialogDescription>A payment that covers the balance marks the invoice as paid.</DialogDescription>
        </DialogHeader>
        {open ? (
          <PaymentForm
            balanceCents={balanceCents}
            onCancel={() => onOpenChange(false)}
            onRecord={async (amountCents, method, reference) => {
              await onRecord(amountCents, method, reference);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
