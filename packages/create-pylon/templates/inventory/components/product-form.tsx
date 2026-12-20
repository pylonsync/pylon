"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { changedFields } from "@/lib/changes";
import { parseAmount, parseCount, type Product } from "@/lib/stock";

/** A product as the form submits it. Money is in cents, counts in whole units. */
export interface ProductDraft {
  sku: string;
  name: string;
  category: string | null;
  unitCostCents: number;
  unitPriceCents: number;
  reorderPoint: number;
}

const dollars = (cents: number | null | undefined) =>
  cents ? (Number(cents) / 100).toFixed(2) : "";

/**
 * The form's fields as typed: text as it is in the input, money and counts
 * parsed. An edit compares this shape with the saved product, so a field
 * counts as changed only when the person changed it. Removing spaces from a
 * saved value is a change.
 */
type TypedFields = Omit<ProductDraft, "category"> & { category: string };

function typedOf(product: Product): TypedFields {
  return {
    sku: product.sku,
    name: product.name,
    category: product.category ?? "",
    unitCostCents: Number(product.unitCostCents) || 0,
    unitPriceCents: Number(product.unitPriceCents) || 0,
    reorderPoint: Number(product.reorderPoint) || 0,
  };
}

/**
 * The fields of a product, for a new one or an edit. Money and counts are
 * parsed here, so everything after the form is integers.
 *
 * A new product submits every field. An edit submits only the fields that
 * differ from the values the form opened with, so a save does not undo a
 * teammate's change to another field.
 */
export function ProductForm({
  product,
  submitLabel,
  onSubmit,
  onCancel,
}: {
  /** The product to edit. Omit it for a new product. */
  product?: Product;
  submitLabel: string;
  /** Every field for a new product; only the changed fields for an edit. */
  onSubmit: (draft: Partial<ProductDraft>) => void | Promise<void>;
  onCancel: () => void;
}) {
  // The values the edit opened with. Later changes to `product` from sync
  // do not move this, so a teammate's change is not counted as this edit.
  const [opened] = useState(() => (product ? typedOf(product) : null));
  const [sku, setSku] = useState(product?.sku ?? "");
  const [name, setName] = useState(product?.name ?? "");
  const [category, setCategory] = useState(product?.category ?? "");
  const [cost, setCost] = useState(dollars(product?.unitCostCents));
  const [price, setPrice] = useState(dollars(product?.unitPriceCents));
  const [reorder, setReorder] = useState(product?.reorderPoint ? String(product.reorderPoint) : "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // An empty field is zero. Text that is not a number is an error.
  const costCents = cost.trim() ? parseAmount(cost) : 0;
  const priceCents = price.trim() ? parseAmount(price) : 0;
  const reorderPoint = reorder.trim() ? parseCount(reorder) : 0;
  const badCost = costCents === null || costCents < 0;
  const badPrice = priceCents === null || priceCents < 0;
  const badReorder = reorderPoint === null || reorderPoint < 0;
  const canSubmit =
    sku.trim() !== "" && name.trim() !== "" && !badCost && !badPrice && !badReorder && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      const typed: TypedFields = {
        sku,
        name,
        category,
        unitCostCents: costCents ?? 0,
        unitPriceCents: priceCents ?? 0,
        reorderPoint: reorderPoint ?? 0,
      };
      const draft: ProductDraft = {
        ...typed,
        sku: sku.trim(),
        name: name.trim(),
        category: category.trim() || null,
      };
      if (!opened) {
        await onSubmit(draft);
        return;
      }
      // The changed fields, each sent in its normalized form. A field whose
      // normalized form is the saved value is left out, so the save does not
      // write the value the form opened with over a teammate's change.
      const saved: ProductDraft = { ...opened, category: opened.category || null };
      const changed = (Object.keys(changedFields(opened, typed)) as Array<keyof ProductDraft>).filter(
        (key) => draft[key] !== saved[key],
      );
      await onSubmit(Object.fromEntries(changed.map((key) => [key, draft[key]])) as Partial<ProductDraft>);
    } catch (err) {
      setError(saveError(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <div className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-3">
          <Field>
            <FieldLabel htmlFor="product-sku">SKU</FieldLabel>
            <Input
              id="product-sku"
              autoFocus
              required
              autoComplete="off"
              className="font-mono"
              placeholder="CFE-001"
              value={sku}
              onChange={(event) => setSku(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="product-category">Category</FieldLabel>
            <Input
              id="product-category"
              autoComplete="off"
              placeholder="Coffee"
              value={category}
              onChange={(event) => setCategory(event.target.value)}
            />
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="product-name">Name</FieldLabel>
          <Input
            id="product-name"
            required
            autoComplete="off"
            placeholder="House Blend, 1kg"
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        </Field>
        <div className="grid grid-cols-3 gap-3">
          <MoneyField id="product-cost" label="Unit cost" value={cost} invalid={badCost} onChange={setCost} />
          <MoneyField id="product-price" label="Unit price" value={price} invalid={badPrice} onChange={setPrice} />
          <Field data-invalid={badReorder || undefined}>
            <FieldLabel htmlFor="product-reorder">Reorder at</FieldLabel>
            <Input
              id="product-reorder"
              inputMode="numeric"
              autoComplete="off"
              placeholder="12"
              aria-invalid={badReorder || undefined}
              value={reorder}
              onChange={(event) => setReorder(event.target.value)}
            />
          </Field>
        </div>
        {badCost || badPrice || badReorder ? (
          <FieldError className="-mt-3">
            Type an amount such as 9.40 and a whole number of units.
          </FieldError>
        ) : null}
        {error ? <FieldError>{error}</FieldError> : null}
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

function MoneyField({
  id,
  label,
  value,
  invalid,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  invalid: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <Field data-invalid={invalid || undefined}>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <InputGroup>
        <InputGroupAddon>
          <InputGroupText>$</InputGroupText>
        </InputGroupAddon>
        <InputGroupInput
          id={id}
          inputMode="decimal"
          autoComplete="off"
          placeholder="0.00"
          aria-invalid={invalid || undefined}
          value={value}
          onChange={(event) => onChange(event.target.value)}
        />
      </InputGroup>
    </Field>
  );
}

/** The message for a failed save. The SKU index is unique, so a repeat SKU fails. */
export function saveError(err: unknown): string {
  const message = err instanceof Error ? err.message : "";
  if (/unique/i.test(message) && /sku/i.test(message)) return "Another product has this SKU.";
  return message || "The product was not saved. Try again.";
}
