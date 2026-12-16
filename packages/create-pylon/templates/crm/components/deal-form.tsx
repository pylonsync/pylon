"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { OptionSelect } from "@/components/option-select";
import { BOARD_STAGES } from "@/lib/pipeline";

export interface DealDraft {
  title: string;
  companyId: string;
  value: number;
  stage: string;
  closeDate: string;
}

/** The fields of a new deal. `DealDialog` shows it; a test renders it alone. */
export function DealForm({
  companies,
  defaultStage = "lead",
  onSubmit,
  onCancel,
}: {
  companies: Array<{ id: string; name: string }>;
  defaultStage?: string;
  onSubmit: (draft: DealDraft) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState("");
  const [companyId, setCompanyId] = useState("");
  const [value, setValue] = useState("");
  const [stage, setStage] = useState(defaultStage);
  const [closeDate, setCloseDate] = useState("");
  const [busy, setBusy] = useState(false);

  const canSubmit = title.trim().length > 0 && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      await onSubmit({
        title: title.trim(),
        companyId,
        value: Number(value) || 0,
        stage,
        closeDate,
      });
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="deal-title">Title</FieldLabel>
          <Input
            id="deal-title"
            autoFocus
            required
            value={title}
            placeholder="Fleet dispatch rollout"
            onChange={(event) => setTitle(event.target.value)}
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="deal-company">Company</FieldLabel>
          <OptionSelect
            id="deal-company"
            value={companyId}
            placeholder="No company"
            clearLabel="Clear company"
            options={companies.map((company) => ({ value: company.id, label: company.name }))}
            onValueChange={setCompanyId}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field>
            <FieldLabel htmlFor="deal-value">Value</FieldLabel>
            <Input
              id="deal-value"
              type="number"
              min="0"
              step="100"
              inputMode="numeric"
              value={value}
              placeholder="10000"
              onChange={(event) => setValue(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="deal-stage">Stage</FieldLabel>
            <OptionSelect
              id="deal-stage"
              value={stage}
              options={BOARD_STAGES.map((s) => ({ value: s.id, label: s.label }))}
              onValueChange={(next) => setStage(next || defaultStage)}
            />
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="deal-close">Expected close</FieldLabel>
          <Input
            id="deal-close"
            type="date"
            value={closeDate}
            onChange={(event) => setCloseDate(event.target.value)}
          />
        </Field>
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Creating…" : "Create deal"}
        </Button>
      </div>
    </form>
  );
}
