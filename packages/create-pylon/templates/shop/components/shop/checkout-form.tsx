"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { formatPrice, type CartTotals } from "@/lib/shop";

export interface CheckoutDraft {
  name: string;
  setName: (name: string) => void;
  email: string;
  setEmail: (email: string) => void;
  error: string | null;
  setError: (error: string | null) => void;
}

/** The fields and error of a checkout form, kept by whoever calls it. */
export function useCheckoutDraft(): CheckoutDraft {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [error, setError] = useState<string | null>(null);
  return { name, setName, email, setEmail, error, setError };
}

/**
 * The cart's totals and the shopper's name and email. `onSubmit` places the
 * order and returns an error message, or null when the browser moves on.
 * Pass `draft` to keep the fields and the error when the form unmounts, for
 * example when the cart empties while an order is placed.
 */
export function CheckoutForm({
  totals,
  placing,
  onSubmit,
  draft,
}: {
  totals: CartTotals;
  placing: boolean;
  onSubmit: (details: { name: string; email: string }) => Promise<string | null>;
  draft?: CheckoutDraft;
}) {
  const own = useCheckoutDraft();
  const { name, setName, email, setEmail, error, setError } = draft ?? own;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (placing) return;
    if (!name.trim() || !email.trim()) {
      setError("Enter your name and email.");
      return;
    }
    setError(null);
    setError(await onSubmit({ name: name.trim(), email: email.trim() }));
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      <dl className="flex flex-col gap-1.5 text-[14px]">
        <div className="flex justify-between text-muted-foreground">
          <dt>Subtotal</dt>
          <dd className="tabular-nums">{formatPrice(totals.subtotal)}</dd>
        </div>
        <div className="flex justify-between text-muted-foreground">
          <dt>Shipping</dt>
          <dd className="tabular-nums">{totals.shipping === 0 ? "Free" : formatPrice(totals.shipping)}</dd>
        </div>
        <div className="flex justify-between pt-1.5 text-[16px] font-medium">
          <dt>Total</dt>
          <dd className="tabular-nums">{formatPrice(totals.total)}</dd>
        </div>
      </dl>
      <div className="grid gap-2.5 sm:grid-cols-2">
        <Field>
          <FieldLabel htmlFor="checkout-name" className="sr-only">
            Name
          </FieldLabel>
          <Input
            id="checkout-name"
            placeholder="Name"
            autoComplete="name"
            value={name}
            onChange={(event) => setName(event.target.value)}
            className="h-11 rounded-full bg-background px-4"
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="checkout-email" className="sr-only">
            Email
          </FieldLabel>
          <Input
            id="checkout-email"
            type="email"
            placeholder="Email"
            autoComplete="email"
            value={email}
            onChange={(event) => setEmail(event.target.value)}
            className="h-11 rounded-full bg-background px-4"
          />
        </Field>
      </div>
      {error ? (
        <Alert variant="destructive">
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
      <Button type="submit" disabled={placing} className="h-12 rounded-full text-[14.5px] hover:bg-brand">
        {placing ? (
          <>
            <Spinner />
            Placing the order…
          </>
        ) : (
          `Check out · ${formatPrice(totals.total)}`
        )}
      </Button>
    </form>
  );
}
