"use client";

import { useEffect, useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
  FieldSeparator,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import type { ProjectRow } from "@/lib/agency";
import { changedFields, readWholeNumber } from "@/lib/studio";
import { useFormDraft } from "./use-form-draft";
import { draftFrom, ProjectFlagFields, ProjectStoryFields, type ProjectDraft } from "./project-fields";

export type { ProjectDraft };

/**
 * A case study: the card text, the three story sections, and whether it is
 * published and featured. `project` null means a new one.
 */
export function ProjectSheet({
  open,
  project,
  nextOrder,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  project: ProjectRow | null;
  nextOrder: number;
  onOpenChange: (open: boolean) => void;
  /** `changes` holds only the fields that differ from what the sheet opened with. */
  onSave: (draft: ProjectDraft, changes: Partial<ProjectDraft>) => Promise<void>;
}) {
  const { initial, draft, setDraft } = useFormDraft(open, project?.id ?? null, () => draftFrom(project, nextOrder));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = <K extends keyof ProjectDraft>(key: K, value: ProjectDraft[K]) =>
    setDraft((current) => ({ ...current, [key]: value }));

  useEffect(() => {
    if (open) setError(null);
  }, [open]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!draft.title.trim()) return setError("Enter a title.");
    if (readWholeNumber(draft.order) === null) return setError("Enter the order as a whole number, such as 2.");
    setSaving(true);
    setError(null);
    try {
      await onSave(draft, changedFields(initial, draft));
      onOpenChange(false);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setSaving(false);
    }
  }

  return (
    <Sheet open={open} onOpenChange={(next) => (saving ? null : onOpenChange(next))}>
      <SheetContent className="w-full gap-0 sm:max-w-lg">
        <SheetHeader className="border-b">
          <SheetTitle>{project ? "Edit project" : "New project"}</SheetTitle>
          <SheetDescription>The card text shows in the work grid. The story shows on the case study page.</SheetDescription>
        </SheetHeader>
        <form onSubmit={submit} className="flex min-h-0 flex-1 flex-col">
          <div className="flex-1 overflow-y-auto p-4">
            <FieldGroup>
              <Field>
                <FieldLabel htmlFor="project-title">Title</FieldLabel>
                <Input
                  id="project-title"
                  value={draft.title}
                  required
                  autoFocus
                  onChange={(event) => set("title", event.target.value)}
                />
              </Field>
              <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_7rem]">
                <Field>
                  <FieldLabel htmlFor="project-client">Client label</FieldLabel>
                  <Input
                    id="project-client"
                    value={draft.client}
                    placeholder="Fintech, 0 to 1"
                    onChange={(event) => set("client", event.target.value)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="project-year">Year</FieldLabel>
                  <Input
                    id="project-year"
                    value={draft.year}
                    placeholder="2026"
                    inputMode="numeric"
                    onChange={(event) => set("year", event.target.value)}
                  />
                </Field>
              </div>
              <Field>
                <FieldLabel htmlFor="project-summary">Summary</FieldLabel>
                <Input
                  id="project-summary"
                  value={draft.summary}
                  onChange={(event) => set("summary", event.target.value)}
                />
                <FieldDescription>One line. The card shows it below the title.</FieldDescription>
              </Field>
              <Field>
                <FieldLabel htmlFor="project-tags">Tags</FieldLabel>
                <Input
                  id="project-tags"
                  value={draft.tags}
                  placeholder="Product design, iOS"
                  onChange={(event) => set("tags", event.target.value)}
                />
                <FieldDescription>Separate the tags with commas.</FieldDescription>
              </Field>
              <FieldSeparator />
              <ProjectStoryFields draft={draft} set={set} />
              <FieldSeparator />
              <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_7rem]">
                <Field>
                  <FieldLabel htmlFor="project-url">Live URL</FieldLabel>
                  <Input
                    id="project-url"
                    type="url"
                    value={draft.liveUrl}
                    placeholder="https://"
                    onChange={(event) => set("liveUrl", event.target.value)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="project-order">Order</FieldLabel>
                  <Input
                    id="project-order"
                    inputMode="numeric"
                    value={draft.order}
                    className="tabular-nums"
                    onChange={(event) => set("order", event.target.value)}
                  />
                </Field>
              </div>
              <ProjectFlagFields draft={draft} set={set} />
              {error ? (
                <Alert variant="destructive">
                  <AlertDescription>{error}</AlertDescription>
                </Alert>
              ) : null}
            </FieldGroup>
          </div>
          <SheetFooter className="flex-row justify-end border-t">
            <Button type="button" variant="outline" disabled={saving} onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={saving}>
              {saving ? "Saving…" : project ? "Save" : "Add project"}
            </Button>
          </SheetFooter>
        </form>
      </SheetContent>
    </Sheet>
  );
}
