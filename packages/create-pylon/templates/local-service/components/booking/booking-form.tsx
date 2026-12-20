"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { labelWhen } from "@/lib/labels";

export interface BookingDraft {
  name: string;
  email: string;
  phone: string;
}

export interface BookingFormState {
  name: string;
  setName: (name: string) => void;
  email: string;
  setEmail: (email: string) => void;
  phone: string;
  setPhone: (phone: string) => void;
  pending: boolean;
  setPending: (pending: boolean) => void;
  error: string | null;
  setError: (error: string | null) => void;
  /** Empty the fields, for the next booking. */
  clear: () => void;
}

/** The fields, the request state and the error of a booking form. */
export function useBookingFormState(): BookingFormState {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [phone, setPhone] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const clear = () => {
    setName("");
    setEmail("");
    setPhone("");
    setError(null);
  };
  return { name, setName, email, setEmail, phone, setPhone, pending, setPending, error, setError, clear };
}

/**
 * The visitor's contact details for the chosen time. `onSubmit` returns an
 * error message to show, or null when the booking went through. Pass `state`
 * to keep the details and the request state when the chosen time changes.
 */
export function BookingForm({
  serviceName,
  startsAt,
  onChange,
  onSubmit,
  state,
}: {
  serviceName: string;
  startsAt: string;
  /** Go back to the grid and pick another time. */
  onChange: () => void;
  onSubmit: (draft: BookingDraft) => Promise<string | null>;
  state?: BookingFormState;
}) {
  const own = useBookingFormState();
  const { name, setName, email, setEmail, phone, setPhone, pending, setPending, error, setError } = state ?? own;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (pending) return;
    if (!name.trim() || !email.trim()) {
      setError("Enter your name and email.");
      return;
    }
    setPending(true);
    setError(null);
    const message = await onSubmit({ name: name.trim(), email: email.trim(), phone: phone.trim() });
    setPending(false);
    setError(message);
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-5 border border-ink/40 bg-paper p-5">
      <div className="flex items-start justify-between gap-3">
        <p className="text-sm font-medium">
          {serviceName} · {labelWhen(startsAt)}
        </p>
        <Button
          type="button"
          variant="link"
          size="sm"
          disabled={pending}
          className="h-auto p-0 text-ink"
          onClick={onChange}
        >
          Change
        </Button>
      </div>
      <FieldGroup className="grid gap-4 sm:grid-cols-2">
        <Field>
          <FieldLabel htmlFor="booking-name">Name</FieldLabel>
          <Input
            id="booking-name"
            autoComplete="name"
            required
            value={name}
            onChange={(event) => setName(event.target.value)}
            className="h-10 bg-cream"
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="booking-email">Email</FieldLabel>
          <Input
            id="booking-email"
            type="email"
            autoComplete="email"
            required
            value={email}
            onChange={(event) => setEmail(event.target.value)}
            className="h-10 bg-cream"
          />
        </Field>
        <Field className="sm:col-span-2">
          <FieldLabel htmlFor="booking-phone">Phone</FieldLabel>
          <Input
            id="booking-phone"
            type="tel"
            autoComplete="tel"
            value={phone}
            onChange={(event) => setPhone(event.target.value)}
            className="h-10 bg-cream"
          />
          <FieldDescription>Optional. The shop calls this number if the time changes.</FieldDescription>
        </Field>
      </FieldGroup>
      {error ? (
        <Alert variant="destructive">
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
      <div className="flex flex-col gap-2">
        <Button type="submit" size="lg" disabled={pending} className="h-11 font-display text-[20px] tracking-[0.04em]">
          {pending ? "Booking…" : "Confirm booking"}
        </Button>
        <p className="text-center text-xs text-muted-foreground">You pay at the shop. Booking is free.</p>
      </div>
    </form>
  );
}
