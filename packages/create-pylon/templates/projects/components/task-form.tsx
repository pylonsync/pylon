"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { OptionSelect, type Option } from "@/components/option-select";
import { TASK_STATUSES, parseDuration } from "@/lib/work";

/** A new task as the form submits it. */
export interface TaskDraft {
  title: string;
  status: string;
  assigneeId: string | null;
  estimateMinutes: number;
}

const STATUS_OPTIONS = TASK_STATUSES.map((status) => ({ value: status.id, label: status.label }));

/** The fields of a new task. */
export function TaskForm({
  members,
  defaultStatus = "todo",
  onSubmit,
  onCancel,
}: {
  members: Option[];
  defaultStatus?: string;
  onSubmit: (draft: TaskDraft) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState("");
  const [status, setStatus] = useState(defaultStatus);
  const [assigneeId, setAssigneeId] = useState("");
  const [estimate, setEstimate] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const estimateMinutes = estimate.trim() ? parseDuration(estimate) : 0;
  const badEstimate = estimateMinutes === null;
  const canSubmit = title.trim() !== "" && !badEstimate && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit({
        title: title.trim(),
        status,
        assigneeId: assigneeId || null,
        estimateMinutes: estimateMinutes ?? 0,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "The task was not added. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="task-title">Title</FieldLabel>
          <Input
            id="task-title"
            autoFocus
            required
            autoComplete="off"
            placeholder="Dispatcher board UI"
            value={title}
            onChange={(event) => setTitle(event.target.value)}
          />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field>
            <FieldLabel htmlFor="task-status">Status</FieldLabel>
            <OptionSelect
              id="task-status"
              value={status}
              options={STATUS_OPTIONS}
              onValueChange={(next) => next && setStatus(next)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="task-assignee">Assignee</FieldLabel>
            <OptionSelect
              id="task-assignee"
              value={assigneeId}
              placeholder="Nobody"
              clearLabel="Clear assignee"
              options={members}
              onValueChange={setAssigneeId}
            />
          </Field>
        </div>
        <Field data-invalid={badEstimate || undefined}>
          <FieldLabel htmlFor="task-estimate">Estimate</FieldLabel>
          <Input
            id="task-estimate"
            autoComplete="off"
            placeholder="4h"
            aria-invalid={badEstimate || undefined}
            value={estimate}
            onChange={(event) => setEstimate(event.target.value)}
          />
          {badEstimate ? <FieldError>Type a time, such as 4h, 1h30 or 45m.</FieldError> : null}
        </Field>
        {error ? <FieldError>{error}</FieldError> : null}
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Adding…" : "Add task"}
        </Button>
      </div>
    </form>
  );
}
