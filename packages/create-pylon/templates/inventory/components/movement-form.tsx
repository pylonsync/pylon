"use client";

import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { OptionSelect } from "@/components/option-select";
import { ProductPicker, type PickerProduct } from "@/components/product-picker";
import { REASONS, parseCount, reasonById } from "@/lib/stock";

export interface MovementDraft {
  productId: string;
  /** Signed whole units, never zero. */
  delta: number;
  reason: string;
  note: string;
}

const REASON_OPTIONS = REASONS.map((reason) => ({ value: reason.id, label: reason.label }));

/**
 * The fields of a movement.
 *
 * The person types a POSITIVE count and picks a reason; the direction comes
 * from the reason. Asking someone to type "-3" for a sale is how you get a "+3"
 * sale and a shelf that disagrees with the system.
 *
 * "Stock count" is the exception: it sets the level TO a number, because that
 * is what counting a shelf produces. The form turns it into a delta from the
 * current level, so the ledger only ever receives deltas.
 */
export function MovementForm({
  products,
  currentLevel,
  defaultProductId,
  onSubmit,
  onCancel,
  onProductGone,
}: {
  products: PickerProduct[];
  /** On-hand for a product, so a stock count can be turned into a delta. */
  currentLevel: (productId: string) => number;
  defaultProductId?: string;
  onSubmit: (draft: MovementDraft) => void | Promise<void>;
  onCancel: () => void;
  /** The chosen product left `products`, for example because it was archived. */
  onProductGone?: () => void;
}) {
  const [productId, setProductId] = useState(defaultProductId ?? "");
  const [reason, setReason] = useState("received");
  const [count, setCount] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  // True after the server records the movement. A later archive does not undo it.
  const recorded = useRef(false);
  const productGone = productId !== "" && !products.some((p) => p.id === productId);
  const onGone = useRef(onProductGone);
  onGone.current = onProductGone;
  // Once per loss: a draft for a product that takes no movements cannot be saved.
  // While a request runs, wait for its answer: the movement can commit before
  // the archive. Report the loss only if the movement was not recorded.
  useEffect(() => {
    if (productGone && !busy && !recorded.current) onGone.current?.();
  }, [productGone, busy]);
  const [error, setError] = useState<string | null>(null);

  const isCount = reason === "count";
  const parsed = parseCount(count);
  const level = productId ? currentLevel(productId) : 0;

  // For a stock count the typed number is the NEW level, so the delta is the
  // difference. For every other reason the reason supplies the sign.
  const delta = useMemo(() => {
    if (parsed === null) return null;
    if (isCount) return parsed - level;
    const magnitude = Math.abs(parsed);
    if (magnitude === 0) return null;
    return reasonById(reason)?.direction === "out" ? -magnitude : magnitude;
  }, [parsed, isCount, level, reason]);

  const wouldGoNegative = !isCount && delta !== null && level + delta < 0;
  const unchanged = isCount && delta === 0;
  const canSubmit = productId !== "" && delta !== null && delta !== 0 && !wouldGoNegative && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit || delta === null) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit({ productId, delta, reason, note: note.trim() });
      recorded.current = true;
    } catch (err) {
      setError(err instanceof Error ? err.message : "The movement was not recorded. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="movement-product">Product</FieldLabel>
          <ProductPicker
            id="movement-product"
            products={products}
            value={productId}
            onValueChange={setProductId}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field>
            <FieldLabel htmlFor="movement-reason">Reason</FieldLabel>
            <OptionSelect
              id="movement-reason"
              value={reason}
              options={REASON_OPTIONS}
              onValueChange={(next) => next && setReason(next)}
            />
          </Field>
          <Field data-invalid={wouldGoNegative || undefined}>
            <FieldLabel htmlFor="movement-count">{isCount ? "Counted" : "Quantity"}</FieldLabel>
            <Input
              id="movement-count"
              inputMode="numeric"
              autoComplete="off"
              placeholder={isCount ? String(level) : "10"}
              aria-invalid={wouldGoNegative || undefined}
              value={count}
              onChange={(event) => setCount(event.target.value)}
            />
          </Field>
        </div>
        {productId ? (
          <FieldDescription className="tabular -mt-3">
            On hand {level}
            {delta !== null && delta !== 0 ? ` → ${level + delta}` : ""}
          </FieldDescription>
        ) : null}
        {wouldGoNegative ? (
          <FieldError className="-mt-3">
            The level cannot go below zero. If the shelf has a different count, record a stock
            count.
          </FieldError>
        ) : null}
        {unchanged ? (
          <FieldDescription className="-mt-3">The count is the same as on hand.</FieldDescription>
        ) : null}
        <Field>
          <FieldLabel htmlFor="movement-note">Note</FieldLabel>
          <Input
            id="movement-note"
            autoComplete="off"
            placeholder="PO number or reason"
            value={note}
            onChange={(event) => setNote(event.target.value)}
          />
        </Field>
        {error ? <FieldError>{error}</FieldError> : null}
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Recording…" : "Record"}
        </Button>
      </div>
    </form>
  );
}
