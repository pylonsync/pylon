"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { lineTotalCents, money, parseAmount, parseQuantity, quantity } from "@/lib/billing";

export interface LineDraft {
  description: string;
  quantityMilli: number;
  unitPriceCents: number;
}

/**
 * The fields of one billable line. The amount under the fields is the
 * quantity times the unit price, rounded once, as on the invoice.
 * `LineItemDialog` shows it; a test renders it alone.
 */
export function LineItemForm({
  initial,
  submitLabel,
  onSubmit,
  onCancel,
}: {
  /** The line to edit. Leave it out for a new line. */
  initial?: LineDraft;
  submitLabel: string;
  onSubmit: (draft: LineDraft) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [description, setDescription] = useState(initial?.description ?? "");
  const [qty, setQty] = useState(initial ? quantity(initial.quantityMilli) : "1");
  const [price, setPrice] = useState(initial ? (initial.unitPriceCents / 100).toFixed(2) : "");
  const [busy, setBusy] = useState(false);

  const parsedQty = parseQuantity(qty);
  const parsedPrice = parseAmount(price);
  const badQty = qty.trim() !== "" && (parsedQty === null || parsedQty <= 0);
  const badPrice = price.trim() !== "" && parsedPrice === null;
  const canSubmit =
    description.trim().length > 0 &&
    parsedQty !== null &&
    parsedQty > 0 &&
    parsedPrice !== null &&
    !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      await onSubmit({
        description: description.trim(),
        quantityMilli: parsedQty as number,
        unitPriceCents: parsedPrice as number,
      });
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  const amount =
    parsedQty !== null && parsedPrice !== null
      ? money(lineTotalCents({ quantityMilli: parsedQty, unitPriceCents: parsedPrice }))
      : null;

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="line-description">Description</FieldLabel>
          <Input
            id="line-description"
            autoFocus
            required
            value={description}
            placeholder="Senior engineering"
            onChange={(event) => setDescription(event.target.value)}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field data-invalid={badQty || undefined}>
            <FieldLabel htmlFor="line-quantity">Quantity</FieldLabel>
            <Input
              id="line-quantity"
              inputMode="decimal"
              className="text-right tabular"
              aria-invalid={badQty || undefined}
              value={qty}
              onChange={(event) => setQty(event.target.value)}
            />
            {badQty ? <FieldError>Enter a number more than 0.</FieldError> : null}
          </Field>
          <Field data-invalid={badPrice || undefined}>
            <FieldLabel htmlFor="line-price">Unit price</FieldLabel>
            <InputGroup>
              <InputGroupAddon>
                <InputGroupText>$</InputGroupText>
              </InputGroupAddon>
              <InputGroupInput
                id="line-price"
                inputMode="decimal"
                className="text-right tabular"
                placeholder="165.00"
                aria-invalid={badPrice || undefined}
                value={price}
                onChange={(event) => setPrice(event.target.value)}
              />
            </InputGroup>
            {badPrice ? <FieldError>Enter an amount, such as 165.00.</FieldError> : null}
          </Field>
        </div>
        <FieldDescription className="tabular text-right">
          Amount {amount ?? "—"}
        </FieldDescription>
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
