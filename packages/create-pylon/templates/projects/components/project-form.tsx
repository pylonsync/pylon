"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { DatePicker } from "@/components/date-picker";
import { OptionSelect } from "@/components/option-select";
import { changedFields } from "@/lib/changes";
import { calendarDay } from "@/lib/format";
import { parseDuration, parseRate, type Project } from "@/lib/work";

/** A project as the form submits it. Budget in minutes, rate in cents. */
export interface ProjectDraft {
  name: string;
  clientId: string | null;
  budgetMinutes: number;
  hourlyRateCents: number;
  dueDate: string | null;
}

/** A saved project in the shape the form submits. */
function draftOf(project: Project): ProjectDraft {
  return {
    name: project.name,
    clientId: project.clientId || null,
    budgetMinutes: Number(project.budgetMinutes) || 0,
    hourlyRateCents: Number(project.hourlyRateCents) || 0,
    dueDate: calendarDay(project.dueDate) || null,
  };
}

/**
 * The fields of a project, for a new one or an edit. The budget accepts the
 * forms people type ("80h", "1h30", "90"); the rate is dollars per hour. The
 * due date is a day, "YYYY-MM-DD".
 *
 * A new project submits every field. An edit submits only the fields that
 * differ from the values the form opened with, so a save does not undo a
 * teammate's change to another field.
 */
export function ProjectForm({
  project,
  clients,
  defaultClientId,
  submitLabel,
  onSubmit,
  onCancel,
}: {
  /** The project to edit. Omit it for a new project. */
  project?: Project;
  clients: Array<{ id: string; name: string }>;
  defaultClientId?: string;
  submitLabel: string;
  /** Every field for a new project; only the changed fields for an edit. */
  onSubmit: (draft: Partial<ProjectDraft>) => void | Promise<void>;
  onCancel: () => void;
}) {
  // The values the edit opened with. Later changes to `project` from sync
  // do not move this, so a teammate's change is not counted as this edit.
  const [opened] = useState(() => (project ? draftOf(project) : null));
  const [name, setName] = useState(project?.name ?? "");
  const [clientId, setClientId] = useState(project?.clientId ?? defaultClientId ?? "");
  const [budget, setBudget] = useState(project?.budgetMinutes ? hoursText(project.budgetMinutes) : "");
  const [rate, setRate] = useState(
    project?.hourlyRateCents ? String(Number(project.hourlyRateCents) / 100) : "",
  );
  const [due, setDue] = useState(calendarDay(project?.dueDate));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const budgetMinutes = budget.trim() ? parseBudget(budget) : 0;
  const rateCents = rate.trim() ? parseRate(rate) : 0;
  const badBudget = budgetMinutes === null;
  const badRate = rateCents === null;
  const canSubmit = name.trim() !== "" && !badBudget && !badRate && !busy;

  const options = [...clients]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((client) => ({ value: client.id, label: client.name }));

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      const draft: ProjectDraft = {
        name: name.trim(),
        clientId: clientId || null,
        budgetMinutes: budgetMinutes ?? 0,
        hourlyRateCents: rateCents ?? 0,
        dueDate: due || null,
      };
      await onSubmit(opened ? changedFields(opened, draft) : draft);
    } catch (err) {
      setError(err instanceof Error ? err.message : "The project was not saved. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="project-name">Name</FieldLabel>
          <Input
            id="project-name"
            autoFocus
            required
            autoComplete="off"
            placeholder="Dispatch portal"
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        </Field>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="project-client">Client</FieldLabel>
            <OptionSelect
              id="project-client"
              value={clientId}
              placeholder="No client"
              clearLabel="Clear client"
              options={options}
              onValueChange={setClientId}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="project-due">Due</FieldLabel>
            <DatePicker id="project-due" value={due} onValueChange={setDue} />
          </Field>
        </div>
        <div className="grid grid-cols-2 gap-3">
          <Field data-invalid={badBudget || undefined}>
            <FieldLabel htmlFor="project-budget">Budget</FieldLabel>
            <Input
              id="project-budget"
              autoComplete="off"
              placeholder="80h"
              aria-invalid={badBudget || undefined}
              value={budget}
              onChange={(event) => setBudget(event.target.value)}
            />
            {badBudget ? (
              <FieldError>Type hours, such as 80h or 12h30.</FieldError>
            ) : (
              <FieldDescription>Hours of work agreed with the client.</FieldDescription>
            )}
          </Field>
          <Field data-invalid={badRate || undefined}>
            <FieldLabel htmlFor="project-rate">Hourly rate</FieldLabel>
            <InputGroup>
              <InputGroupAddon>
                <InputGroupText>$</InputGroupText>
              </InputGroupAddon>
              <InputGroupInput
                id="project-rate"
                inputMode="decimal"
                autoComplete="off"
                placeholder="165"
                aria-invalid={badRate || undefined}
                value={rate}
                onChange={(event) => setRate(event.target.value)}
              />
            </InputGroup>
            {badRate ? <FieldError>Type an amount, such as 165.</FieldError> : null}
          </Field>
        </div>
        {error ? <FieldError>{error}</FieldError> : null}
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Saving…" : submitLabel}
        </Button>
      </div>
    </form>
  );
}

/**
 * A budget in minutes. A bare number is HOURS here ("80" is 80h), unlike a
 * time entry, where a bare number is minutes. Nobody budgets a project in
 * minutes.
 */
export function parseBudget(input: string): number | null {
  const text = input.trim().toLowerCase();
  if (/^\d+(\.\d+)?$/.test(text)) return Math.round(Number(text) * 60);
  const minutes = parseDuration(text);
  return minutes !== null && minutes >= 0 ? minutes : null;
}

/** A budget as the field shows it: "80h" or "12h30". Never days. */
export function hoursText(minutes: number): string {
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? `${hours}h` : `${hours}h${rest}`;
}
