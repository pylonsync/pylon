"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { duration, parseDuration } from "@/lib/work";

/**
 * Log time against a task. The field accepts however people write time:
 * "90", "1.5h", "1h30", "45m". Rejecting "1h30" because it is not "90" is the
 * kind of friction that stops time being logged at all.
 *
 * A leading minus logs a correction: "-30m" takes 30 minutes off the task.
 * Entries are never edited, so this is how a mistake is fixed.
 *
 * After a log the fields clear, so the next entry starts empty.
 */
export function LogTimeForm({
  onLog,
}: {
  onLog: (minutes: number, note: string) => void | Promise<void>;
}) {
  const [value, setValue] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const minutes = parseSignedDuration(value);
  const tooMuch = minutes !== null && Math.abs(minutes) > 1440;
  const unreadable = minutes === null && value.trim() !== "";
  const canSubmit = minutes !== null && minutes !== 0 && !tooMuch && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit || minutes === null) return;
    setBusy(true);
    setError(null);
    try {
      await onLog(minutes, note.trim());
      setValue("");
      setNote("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "The time was not logged. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-3">
      <FieldGroup className="gap-3">
        <div className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-3">
          <Field data-invalid={tooMuch || unreadable || undefined}>
            <FieldLabel htmlFor="time-value">Time</FieldLabel>
            <Input
              id="time-value"
              autoComplete="off"
              placeholder="1h30"
              aria-invalid={tooMuch || unreadable || undefined}
              value={value}
              onChange={(event) => setValue(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="time-note">Note</FieldLabel>
            <Input
              id="time-note"
              autoComplete="off"
              placeholder="Optional"
              value={note}
              onChange={(event) => setNote(event.target.value)}
            />
          </Field>
        </div>
        {tooMuch ? (
          <FieldError>That is more than one day. Check the value.</FieldError>
        ) : unreadable ? (
          <FieldError>Type 90, 1.5h, 1h30 or 45m.</FieldError>
        ) : minutes !== null ? (
          <FieldDescription>
            {minutes < 0 ? `A correction of −${duration(Math.abs(minutes))}` : duration(minutes)}
          </FieldDescription>
        ) : null}
        {error ? <FieldError>{error}</FieldError> : null}
      </FieldGroup>
      <Button type="submit" size="sm" className="justify-self-end" disabled={!canSubmit}>
        {busy ? "Logging…" : "Log time"}
      </Button>
    </form>
  );
}

/** `parseDuration`, with a leading minus for a correction. */
export function parseSignedDuration(input: string): number | null {
  const text = input.trim();
  const negative = text.startsWith("-") || text.startsWith("−");
  const minutes = parseDuration(negative ? text.slice(1) : text);
  if (minutes === null) return null;
  return negative ? -minutes : minutes;
}
