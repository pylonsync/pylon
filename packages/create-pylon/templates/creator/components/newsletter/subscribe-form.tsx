"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldError } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

export type SubscribeResult = { alreadyJoined: boolean };

/**
 * The newsletter's email form. `onSubscribe` returns whether the email was on
 * the list already; a rejected promise shows its message under the field.
 */
export function SubscribeForm({
  ctaLabel,
  placeholder,
  successMessage,
  onSubscribe,
}: {
  ctaLabel: string;
  placeholder: string;
  successMessage: string;
  onSubscribe: (email: string) => Promise<SubscribeResult>;
}) {
  const [email, setEmail] = useState("");
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState<SubscribeResult | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const value = email.trim();
    if (!value || pending) return;
    setPending(true);
    setError(null);
    try {
      setResult(await onSubscribe(value));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong. Try again.");
    } finally {
      setPending(false);
    }
  }

  if (result) {
    return (
      <p role="status" className="border-l-2 border-brand pl-4 text-[17.5px] leading-[1.65] text-ink">
        {result.alreadyJoined ? "You are already on the list." : successMessage}
      </p>
    );
  }

  return (
    <form onSubmit={submit} className="max-w-md">
      <Field data-invalid={error ? true : undefined}>
        <div className="flex gap-2">
          <Input
            type="email"
            inputMode="email"
            autoComplete="email"
            required
            value={email}
            placeholder={placeholder}
            aria-label="Email address"
            aria-invalid={error ? true : undefined}
            className="h-11 min-w-0 flex-1 bg-background px-3.5 text-base"
            onChange={(event) => setEmail(event.target.value)}
          />
          <Button type="submit" disabled={pending} className="h-11 px-5 text-base">
            {pending ? "Subscribing…" : ctaLabel}
          </Button>
        </div>
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
    </form>
  );
}
