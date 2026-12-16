"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Field, FieldDescription, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { LIMITS } from "@/lib/requests";

/** The workspace name in the sidebar. Only an admin can change it. */
export function WorkspaceNameForm({
  name,
  canEdit,
  onSave,
}: {
  name: string;
  canEdit: boolean;
  /** Rejects when the server refuses; the form shows the error. */
  onSave: (name: string) => Promise<void>;
}) {
  const [value, setValue] = useState(name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const changed = value.trim() !== name;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!changed || busy) return;
    if (!value.trim()) {
      setError("Enter a workspace name.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onSave(value.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : "The name was not saved. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-labelledby="workspace-heading">
      <Card>
        <CardHeader>
          <CardTitle id="workspace-heading">Workspace</CardTitle>
          <CardDescription>The name shows at the top of the sidebar for everyone on the team.</CardDescription>
        </CardHeader>
        <CardContent>
          <form onSubmit={submit} className="grid gap-4">
            <Field data-invalid={error ? true : undefined}>
              <FieldLabel htmlFor="workspace-name">Name</FieldLabel>
              <Input
                id="workspace-name"
                maxLength={LIMITS.workspaceName}
                disabled={!canEdit}
                aria-invalid={error ? true : undefined}
                value={value}
                onChange={(event) => setValue(event.target.value)}
              />
              {error ? <FieldError>{error}</FieldError> : null}
              {canEdit ? null : <FieldDescription>Only an admin can change the name.</FieldDescription>}
            </Field>
            {canEdit ? (
              <div className="flex justify-end">
                <Button type="submit" size="sm" disabled={!changed || busy}>
                  {busy ? "Saving…" : "Save"}
                </Button>
              </div>
            ) : null}
          </form>
        </CardContent>
      </Card>
    </section>
  );
}
