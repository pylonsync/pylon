"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { changedFields } from "@/lib/changes";
import { MAX_DESCRIPTION, type Project } from "@/lib/projects";

export interface ProjectDraft {
  name: string;
  /** Empty when the project has no description. */
  description: string;
}

/**
 * Creates a project (no `project`) or edits one. `onSave` gets the whole
 * draft and the fields that differ from the values the form opened with; an
 * edit sends only those. The dialog closes when `onSave` resolves, and shows
 * the error when it throws.
 */
export function ProjectDialog({
  open,
  project,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  project?: Project | null;
  onOpenChange: (open: boolean) => void;
  onSave: (draft: ProjectDraft, changed: Partial<ProjectDraft>) => Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        {open ? (
          <ProjectForm
            project={project ?? undefined}
            onSave={async (draft, changed) => {
              await onSave(draft, changed);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

/** The project fields. Exported for tests. */
export function ProjectForm({
  project,
  onSave,
}: {
  project?: Project;
  onSave: (draft: ProjectDraft, changed: Partial<ProjectDraft>) => Promise<void>;
}) {
  // The values the form opened with, compared at save time.
  const [initial] = useState<ProjectDraft>(() => ({
    name: project?.name ?? "",
    description: (project?.description ?? "").trim(),
  }));
  const [name, setName] = useState(initial.name);
  const [description, setDescription] = useState(project?.description ?? "");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!name.trim()) return;
    setPending(true);
    setError(null);
    try {
      const draft = { name: name.trim(), description: description.trim() };
      await onSave(draft, changedFields(initial, draft));
    } catch (err) {
      setError(err instanceof Error ? err.message : "The project was not saved. Try again.");
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-4">
      <DialogHeader>
        <DialogTitle>{project ? "Edit project" : "New project"}</DialogTitle>
        <DialogDescription>
          {project ? "Change the name or the description." : "A project holds the tasks your team works on."}
        </DialogDescription>
      </DialogHeader>
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="project-name">Name</FieldLabel>
          <Input
            id="project-name"
            autoFocus
            required
            maxLength={80}
            placeholder="Website relaunch"
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        </Field>
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="project-description">Description</FieldLabel>
          <Textarea
            id="project-description"
            rows={3}
            maxLength={MAX_DESCRIPTION}
            placeholder="What the project delivers, and by when"
            value={description}
            onChange={(event) => setDescription(event.target.value)}
          />
          <FieldDescription>Optional. Up to {MAX_DESCRIPTION} characters.</FieldDescription>
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
      </FieldGroup>
      <DialogFooter>
        <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
        <Button type="submit" disabled={pending || !name.trim()}>
          {pending ? "Saving…" : project ? "Save changes" : "Create project"}
        </Button>
      </DialogFooter>
    </form>
  );
}
