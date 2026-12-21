"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { StepHeading } from "./wizard-frame";

/** Invites on this step at most. Members can invite more later. */
export const INVITE_SLOTS = 3;

/** Step 2: up to three teammate emails, or skip. */
export function TeamStep({
  busy,
  onSubmit,
  onSkip,
}: {
  busy: boolean;
  /** The emails that look like addresses. */
  onSubmit: (emails: string[]) => void;
  onSkip: () => void;
}) {
  const [emails, setEmails] = useState<string[]>(Array(INVITE_SLOTS).fill(""));

  function submit(event: FormEvent) {
    event.preventDefault();
    onSubmit(emails.map((e) => e.trim()).filter((e) => e.includes("@")));
  }

  return (
    <form onSubmit={submit} className="grid gap-5">
      <StepHeading title="Invite your team">
        Each teammate gets an email with a link to join. You can invite more people from Members.
      </StepHeading>
      <FieldGroup className="gap-2">
        {emails.map((value, i) => (
          <Field key={i}>
            <FieldLabel htmlFor={`invite-${i}`} className="sr-only">
              Teammate email {i + 1}
            </FieldLabel>
            <Input
              id={`invite-${i}`}
              type="email"
              autoFocus={i === 0}
              placeholder={i === 0 ? "teammate@company.com" : "Another email (optional)"}
              value={value}
              onChange={(e) => setEmails(emails.map((x, j) => (j === i ? e.target.value : x)))}
            />
          </Field>
        ))}
      </FieldGroup>
      <div className="grid grid-cols-2 gap-2">
        <Button type="button" variant="outline" size="lg" onClick={onSkip} disabled={busy}>
          Skip
        </Button>
        <Button type="submit" size="lg" disabled={busy}>
          {busy ? "Sending…" : "Send invites"}
        </Button>
      </div>
    </form>
  );
}
