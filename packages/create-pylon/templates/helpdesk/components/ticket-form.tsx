"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import { PRIORITIES } from "@/lib/tickets";

export interface TicketDraft {
  subject: string;
  body: string;
  customerId: string;
  priority: string;
}

const PRIORITY_OPTIONS = PRIORITIES.map((priority) => ({
  value: priority.id,
  label: `${priority.label} · reply in ${priority.firstResponseHours}h`,
}));

/**
 * The fields of a new ticket. The report is required as well as the subject:
 * a thread that starts empty does not tell the next agent what happened.
 * `NewTicketDialog` shows it; a test renders it alone.
 */
export function TicketForm({
  customers,
  onSubmit,
  onCancel,
}: {
  customers: Array<{ id: string; name: string }>;
  onSubmit: (draft: TicketDraft) => void | Promise<void>;
  onCancel: () => void;
}) {
  const [subject, setSubject] = useState("");
  const [body, setBody] = useState("");
  const [customerId, setCustomerId] = useState("");
  const [priority, setPriority] = useState("normal");
  const [busy, setBusy] = useState(false);

  const canSubmit = subject.trim().length > 0 && body.trim().length > 0 && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      await onSubmit({ subject: subject.trim(), body: body.trim(), customerId, priority });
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
          <FieldLabel htmlFor="ticket-subject">Subject</FieldLabel>
          <Input
            id="ticket-subject"
            autoFocus
            required
            value={subject}
            placeholder="Export times out on large date ranges"
            onChange={(event) => setSubject(event.target.value)}
          />
        </Field>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="ticket-customer">Customer</FieldLabel>
            <OptionSelect
              id="ticket-customer"
              value={customerId}
              placeholder="No customer"
              clearLabel="Clear customer"
              options={customers.map((customer) => ({ value: customer.id, label: customer.name }))}
              onValueChange={setCustomerId}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="ticket-priority">Priority</FieldLabel>
            <OptionSelect
              id="ticket-priority"
              value={priority}
              options={PRIORITY_OPTIONS}
              onValueChange={(next) => setPriority(next || "normal")}
            />
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="ticket-body">Report</FieldLabel>
          <Textarea
            id="ticket-body"
            rows={4}
            required
            value={body}
            placeholder="A 90-day export spins, then shows an error."
            onChange={(event) => setBody(event.target.value)}
            className="resize-none"
          />
          <FieldDescription>The first message on the ticket, from the customer.</FieldDescription>
        </Field>
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSubmit}>
          {busy ? "Creating…" : "Create ticket"}
        </Button>
      </div>
    </form>
  );
}
