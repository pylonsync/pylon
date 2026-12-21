"use client";

import { useState } from "react";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { ConfirmDialog } from "@/components/confirm-dialog";

/**
 * Confirms a delete that removes data for good: the person types `phrase`
 * (a name or an email) before the button works.
 */
export function TypeToConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  phrase,
  confirmLabel,
  onConfirm,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description: string;
  phrase: string;
  confirmLabel: string;
  /** Throws to show an error and keep the dialog open. */
  onConfirm: () => Promise<void>;
}) {
  const [typed, setTyped] = useState("");
  const [error, setError] = useState<string | null>(null);
  const armed = typed.trim().toLowerCase() === phrase.trim().toLowerCase();

  return (
    <ConfirmDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          setTyped("");
          setError(null);
        }
        onOpenChange(next);
      }}
      title={title}
      description={description}
      confirmLabel={confirmLabel}
      pendingLabel="Deleting…"
      confirmDisabled={!armed}
      onConfirm={async () => {
        if (!armed) {
          setError(`Type ${phrase} to confirm.`);
          throw new Error("Not confirmed.");
        }
        setError(null);
        try {
          await onConfirm();
        } catch (err) {
          setError(err instanceof Error ? err.message : "The delete failed. Try again.");
          throw err;
        }
      }}
    >
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor="confirm-phrase" className="font-normal text-muted-foreground">
          <span>
            Type <span className="font-medium text-foreground [overflow-wrap:anywhere]">{phrase}</span> to confirm
          </span>
        </FieldLabel>
        <Input
          id="confirm-phrase"
          autoComplete="off"
          value={typed}
          aria-invalid={error ? true : undefined}
          onChange={(event) => setTyped(event.target.value)}
        />
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
    </ConfirmDialog>
  );
}
