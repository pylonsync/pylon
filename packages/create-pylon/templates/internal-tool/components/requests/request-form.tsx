"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import {
  CATEGORIES,
  LIMITS,
  draftProblem,
  formatAmount,
  isCategory,
  parseAmount,
  type Category,
  type RequestDraft,
} from "@/lib/requests";

const CATEGORY_OPTIONS = CATEGORIES.map((c) => ({ value: c.id, label: c.label }));

/** The amount as the field shows it: "1250.00" for 125000 cents. */
function amountText(cents: number | null): string {
  return cents === null ? "" : formatAmount(cents).replace(/[$,]/g, "");
}

/**
 * The fields of a request. With `initial`, the form edits that request and
 * `onSubmit` receives every field; the caller sends only the changed ones.
 */
export function RequestForm({
  initial,
  submitLabel,
  pendingLabel,
  onSubmit,
  onCancel,
}: {
  initial?: RequestDraft;
  submitLabel: string;
  pendingLabel: string;
  onSubmit: (draft: RequestDraft) => Promise<void>;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState(initial?.title ?? "");
  const [details, setDetails] = useState(initial?.details ?? "");
  const [amount, setAmount] = useState(amountText(initial?.amountCents ?? null));
  const [category, setCategory] = useState<Category | "">(initial?.category ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const amountCents = amount.trim() ? parseAmount(amount) : null;
  const badAmount = amount.trim() !== "" && amountCents === null;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || badAmount) return;
    if (!isCategory(category)) {
      setError("Choose a category.");
      return;
    }
    const draft: RequestDraft = {
      title: title.trim(),
      details: details.trim() || null,
      amountCents,
      category,
    };
    const problem = draftProblem(draft);
    if (problem) {
      setError(problem);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onSubmit(draft);
    } catch (err) {
      setError(err instanceof Error ? err.message : "The request was not saved. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="request-title">Title</FieldLabel>
          <Input
            id="request-title"
            autoFocus
            required
            maxLength={LIMITS.title}
            placeholder="Figma seats for the design team"
            value={title}
            onChange={(event) => setTitle(event.target.value)}
          />
        </Field>
        <div className="grid gap-4 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="request-category">Category</FieldLabel>
            <OptionSelect
              id="request-category"
              value={category}
              options={CATEGORY_OPTIONS}
              placeholder="Choose a category"
              onValueChange={setCategory}
            />
          </Field>
          <Field data-invalid={badAmount ? true : undefined}>
            <FieldLabel htmlFor="request-amount">Amount (USD)</FieldLabel>
            <Input
              id="request-amount"
              inputMode="decimal"
              autoComplete="off"
              placeholder="Optional"
              aria-invalid={badAmount ? true : undefined}
              value={amount}
              onChange={(event) => setAmount(event.target.value)}
            />
            {badAmount ? <FieldError>Enter an amount such as 1250 or 1,250.50.</FieldError> : null}
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="request-details">Details</FieldLabel>
          <Textarea
            id="request-details"
            rows={4}
            maxLength={LIMITS.details}
            placeholder="What you need, and why"
            value={details}
            onChange={(event) => setDetails(event.target.value)}
          />
          <FieldDescription>Optional. An admin reads this before a decision.</FieldDescription>
        </Field>
        {error ? <FieldError>{error}</FieldError> : null}
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={busy || badAmount}>
          {busy ? pendingLabel : submitLabel}
        </Button>
      </div>
    </form>
  );
}
