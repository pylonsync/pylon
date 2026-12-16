"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { MAX_NAME } from "@/lib/names";
import { StepHeading } from "./wizard-frame";

/** Step 1: the workspace name, and the person's name when the account has none. */
export function WorkspaceStep({
  initialName,
  initialPerson,
  askPerson,
  busy,
  onSubmit,
}: {
  initialName: string;
  initialPerson: string;
  askPerson: boolean;
  busy: boolean;
  onSubmit: (workspace: string, person: string) => void;
}) {
  const [name, setName] = useState(initialName);
  const [person, setPerson] = useState(initialPerson);
  const ready = name.trim().length > 0 && (!askPerson || person.trim().length > 0);

  function submit(event: FormEvent) {
    event.preventDefault();
    if (ready) onSubmit(name.trim(), person.trim());
  }

  return (
    <form onSubmit={submit} className="grid gap-5">
      <StepHeading title="Set up your workspace">Use your company or team name. You can change it later.</StepHeading>
      <FieldGroup className="gap-4">
        {askPerson ? (
          <Field>
            <FieldLabel htmlFor="person-name">Your name</FieldLabel>
            <Input
              id="person-name"
              autoFocus
              autoComplete="name"
              maxLength={MAX_NAME}
              placeholder="Dana Reyes"
              value={person}
              onChange={(e) => setPerson(e.target.value)}
            />
          </Field>
        ) : null}
        <Field>
          <FieldLabel htmlFor="workspace-name">Workspace name</FieldLabel>
          <Input
            id="workspace-name"
            autoFocus={!askPerson}
            maxLength={80}
            placeholder="Northwind"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </Field>
      </FieldGroup>
      <Button type="submit" size="lg" className="w-full" disabled={busy || !ready}>
        {busy ? "Saving…" : "Continue"}
      </Button>
    </form>
  );
}
