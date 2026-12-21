"use client";

import { useEffect, useRef, useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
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
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { parseUnits, type ProductRow } from "@/lib/shop";

const MAX_ADD = 1000;

/**
 * Adds units to one product's stock. The dialog closes when `onRestock`
 * resolves and stays open when it throws; the caller shows that error.
 */
export function RestockDialog({
  product,
  onOpenChange,
  onRestock,
}: {
  /** The live product row to restock. Null closes the dialog. */
  product: ProductRow | null;
  onOpenChange: (open: boolean) => void;
  onRestock: (product: ProductRow, add: number) => Promise<void>;
}) {
  const [amount, setAmount] = useState("10");
  const [error, setError] = useState<string | null>(null);
  // Each request belongs to one product, and several can run: the dialog
  // can close and open on another product while a request runs. A product
  // with a request running stays locked, and the end of a request closes the
  // dialog only while it shows the same product.
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(() => new Set());
  const running = useRef(new Set<string>());
  const shownId = useRef<string | null>(null);
  useEffect(() => {
    shownId.current = product?.id ?? null;
  });
  const pending = product !== null && pendingIds.has(product.id);

  // Start again only when another product opens. A live stock change gives
  // a new row for the same product and keeps what the owner typed.
  const productId = product?.id ?? null;
  useEffect(() => {
    if (productId) {
      setAmount("10");
      setError(null);
    }
  }, [productId]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!product) return;
    const add = parseUnits(amount);
    if (add === null || add < 1 || add > MAX_ADD) {
      setError(`Enter a whole number from 1 to ${MAX_ADD}.`);
      return;
    }
    const id = product.id;
    if (running.current.has(id)) return;
    setError(null);
    running.current.add(id);
    setPendingIds(new Set(running.current));
    try {
      await onRestock(product, add);
      if (shownId.current === id) onOpenChange(false);
    } catch {
      // The dialog stays open. The caller shows the error.
    } finally {
      running.current.delete(id);
      setPendingIds(new Set(running.current));
    }
  }

  return (
    <Dialog open={product !== null} onOpenChange={onOpenChange} dismissible={!pending}>
      <DialogContent className="sm:max-w-sm">
        <form onSubmit={submit} noValidate className="flex flex-col gap-4">
          <DialogHeader>
            <DialogTitle>Add stock</DialogTitle>
            <DialogDescription>
              {product ? `${product.name} has ${product.stock} in stock.` : null} The shelf updates for every
              shopper.
            </DialogDescription>
          </DialogHeader>
          <Field>
            <FieldLabel htmlFor="restock-amount">Units to add</FieldLabel>
            <Input
              id="restock-amount"
              inputMode="numeric"
              autoComplete="off"
              value={amount}
              onChange={(event) => {
                setAmount(event.target.value);
                setError(null);
              }}
              autoFocus
            />
            {product ? (
              <FieldDescription>
                New stock: {product.stock + (parseUnits(amount) ?? 0)}
              </FieldDescription>
            ) : null}
          </Field>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <DialogFooter>
            <DialogClose render={<Button variant="outline" type="button" />}>Cancel</DialogClose>
            <Button type="submit" disabled={pending}>
              {pending ? "Adding…" : "Add stock"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
