"use client";

import { useEffect, useState, type FormEvent } from "react";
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
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { money } from "@/client/market";
import { parsePrice, percentOfAsk, suggestedOffers } from "@/lib/catalog";

/**
 * The offer form. The dialog closes when `onSubmit` resolves and stays open
 * when it throws; the caller shows that error.
 */
export function OfferDialog({
  open,
  onOpenChange,
  title,
  price,
  sellerName,
  buyerName,
  sending,
  onSubmit,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  price: number;
  sellerName: string;
  buyerName: string;
  sending: boolean;
  onSubmit: (offer: { amount: number; message: string }) => Promise<void>;
}) {
  const suggestions = suggestedOffers(price);
  const [amount, setAmount] = useState(String(suggestions[1] ?? price));
  const [message, setMessage] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const value = parsePrice(amount);

  useEffect(() => {
    if (open) setErr(null);
  }, [open]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (value === null || value <= 0) {
      setErr("Enter an offer amount in dollars, for example 45 or 1,200.");
      return;
    }
    setErr(null);
    try {
      await onSubmit({ amount: value, message });
      onOpenChange(false);
    } catch {
      // The dialog stays open. The caller shows the error.
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange} dismissible={!sending}>
      <DialogContent className="sm:max-w-md">
        <form onSubmit={submit} noValidate className="flex flex-col gap-5">
          <DialogHeader>
            <DialogTitle>Make an offer</DialogTitle>
            <DialogDescription>
              {title} is listed at {money(price)}. {sellerName} can accept or decline.
            </DialogDescription>
          </DialogHeader>
          <Field>
            <FieldLabel htmlFor="offer-amount">Your offer</FieldLabel>
            <InputGroup className="h-14">
              <InputGroupAddon>
                <InputGroupText className="text-2xl font-semibold">$</InputGroupText>
              </InputGroupAddon>
              <InputGroupInput
                id="offer-amount"
                inputMode="decimal"
                autoComplete="off"
                value={amount}
                onChange={(e) => {
                  setAmount(e.target.value);
                  setErr(null);
                }}
                className="text-2xl font-semibold tabular-nums"
              />
              <InputGroupAddon align="inline-end">
                <InputGroupText className="text-xs tabular-nums">{percentOfAsk(value ?? 0, price)}% of ask</InputGroupText>
              </InputGroupAddon>
            </InputGroup>
            {suggestions.length > 0 ? (
              <ToggleGroup
                aria-label="Suggested offers"
                variant="outline"
                size="sm"
                value={value !== null && suggestions.includes(value) ? [String(value)] : []}
                onValueChange={(next) => {
                  if (!next[0]) return;
                  setAmount(next[0]);
                  setErr(null);
                }}
                className="flex-wrap"
              >
                {suggestions.map((s) => (
                  <ToggleGroupItem key={s} value={String(s)} className="rounded-full px-3 tabular-nums">
                    {money(s)}
                  </ToggleGroupItem>
                ))}
              </ToggleGroup>
            ) : null}
          </Field>
          <Field>
            <FieldLabel htmlFor="offer-note">Note to {sellerName} (optional)</FieldLabel>
            <Textarea
              id="offer-note"
              rows={2}
              value={message}
              onChange={(e) => setMessage(e.target.value)}
              placeholder="Pickup time, questions about condition"
            />
            <FieldDescription>You send this offer as {buyerName}.</FieldDescription>
          </Field>
          {err ? (
            <Alert variant="destructive">
              <AlertDescription>{err}</AlertDescription>
            </Alert>
          ) : null}
          <DialogFooter>
            <DialogClose render={<Button variant="outline" type="button" />}>Cancel</DialogClose>
            <Button type="submit" disabled={sending}>
              {sending ? <Spinner /> : null}
              {sending ? "Sending" : value !== null && value > 0 ? `Send offer of ${money(value)}` : "Send offer"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
