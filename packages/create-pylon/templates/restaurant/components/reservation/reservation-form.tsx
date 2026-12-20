"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { labelWhen } from "@/lib/labels";

export interface ReservationDraft {
  name: string;
  email: string;
  phone: string;
  notes: string;
}

export interface ReservationFormState {
  name: string;
  setName: (name: string) => void;
  email: string;
  setEmail: (email: string) => void;
  phone: string;
  setPhone: (phone: string) => void;
  notes: string;
  setNotes: (notes: string) => void;
  pending: boolean;
  setPending: (pending: boolean) => void;
  error: string | null;
  setError: (error: string | null) => void;
  /** Empty the fields, for the next reservation. */
  clear: () => void;
}

/** The fields, the request state and the error of a reservation form. */
export function useReservationFormState(): ReservationFormState {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [phone, setPhone] = useState("");
  const [notes, setNotes] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const clear = () => {
    setName("");
    setEmail("");
    setPhone("");
    setNotes("");
    setError(null);
  };
  return { name, setName, email, setEmail, phone, setPhone, notes, setNotes, pending, setPending, error, setError, clear };
}

/**
 * The guest's details for the chosen seating. `onSubmit` returns an error
 * message to show, or null when the reservation went through. Pass `state`
 * to keep the details and the request state when the chosen seating changes.
 */
export function ReservationForm({
  party,
  startsAt,
  onChange,
  onSubmit,
  state,
}: {
  party: number;
  startsAt: string;
  /** Go back to the grid and pick another seating. */
  onChange: () => void;
  onSubmit: (draft: ReservationDraft) => Promise<string | null>;
  state?: ReservationFormState;
}) {
  const own = useReservationFormState();
  const { name, setName, email, setEmail, phone, setPhone, notes, setNotes, pending, setPending, error, setError } =
    state ?? own;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (pending) return;
    if (!name.trim() || !email.trim()) {
      setError("Enter your name and email.");
      return;
    }
    setPending(true);
    setError(null);
    const message = await onSubmit({
      name: name.trim(),
      email: email.trim(),
      phone: phone.trim(),
      notes: notes.trim(),
    });
    setPending(false);
    setError(message);
  }

  return (
    <form onSubmit={submit} className="flex flex-col gap-5 rounded-xl border bg-muted p-5">
      <div className="flex items-start justify-between gap-3">
        <p className="text-sm font-medium">
          Table for {party} · {labelWhen(startsAt)}
        </p>
        <Button
          type="button"
          variant="link"
          size="sm"
          disabled={pending}
          className="h-auto p-0 text-muted-foreground"
          onClick={onChange}
        >
          Change
        </Button>
      </div>
      <FieldGroup className="grid gap-4 sm:grid-cols-2">
        <Field>
          <FieldLabel htmlFor="reservation-name">Name</FieldLabel>
          <Input
            id="reservation-name"
            autoComplete="name"
            required
            value={name}
            onChange={(event) => setName(event.target.value)}
            className="h-10 bg-card"
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="reservation-email">Email</FieldLabel>
          <Input
            id="reservation-email"
            type="email"
            autoComplete="email"
            required
            value={email}
            onChange={(event) => setEmail(event.target.value)}
            className="h-10 bg-card"
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="reservation-phone">Phone (optional)</FieldLabel>
          <Input
            id="reservation-phone"
            type="tel"
            autoComplete="tel"
            value={phone}
            onChange={(event) => setPhone(event.target.value)}
            className="h-10 bg-card"
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="reservation-notes">Notes (optional)</FieldLabel>
          <Input
            id="reservation-notes"
            placeholder="Allergies, an occasion"
            value={notes}
            onChange={(event) => setNotes(event.target.value)}
            className="h-10 bg-card"
          />
        </Field>
      </FieldGroup>
      {error ? (
        <Alert variant="destructive">
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
      <div className="flex flex-col gap-2">
        <Button type="submit" size="lg" disabled={pending} className="h-10">
          {pending ? "Reserving…" : "Confirm reservation"}
        </Button>
        <p className="text-center text-xs text-muted-foreground">No deposit. The restaurant holds the table for you.</p>
      </div>
    </form>
  );
}
