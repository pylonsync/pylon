"use client";

import { useState, type FormEvent } from "react";
import { Sparkles } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel, FieldSeparator } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { StepHeading } from "./wizard-frame";

/** Step 3: a first project, the sample projects, or skip. */
export function ProjectStep({
  busy,
  onCreate,
  onSamples,
  onSkip,
}: {
  busy: boolean;
  onCreate: (name: string) => void;
  onSamples: () => void;
  onSkip: () => void;
}) {
  const [name, setName] = useState("");

  function submit(event: FormEvent) {
    event.preventDefault();
    if (name.trim()) onCreate(name.trim());
  }

  return (
    <form onSubmit={submit} className="grid gap-5">
      <StepHeading title="Create your first project">Name one thing your team works on this week.</StepHeading>
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="first-project">Project name</FieldLabel>
          <Input
            id="first-project"
            autoFocus
            maxLength={80}
            placeholder="Website redesign"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </Field>
      </FieldGroup>
      <Button type="submit" size="lg" className="w-full" disabled={busy || !name.trim()}>
        {busy ? "Creating…" : "Create project"}
      </Button>
      <FieldSeparator>Or</FieldSeparator>
      <Button
        type="button"
        variant="outline"
        onClick={onSamples}
        disabled={busy}
        className="h-auto w-full items-start justify-start gap-3 p-3.5 text-left font-normal whitespace-normal"
      >
        <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted">
          <Sparkles />
        </span>
        <span className="grid gap-0.5">
          <span className="text-sm font-medium">Start with sample projects</span>
          <span className="text-[13px] leading-snug text-muted-foreground">
            Two projects with 16 tasks, and one archived project. You can delete them.
          </span>
        </span>
      </Button>
      <Button type="button" variant="link" className="text-muted-foreground" onClick={onSkip} disabled={busy}>
        Skip
      </Button>
    </form>
  );
}
