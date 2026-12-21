"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldDescription,
  FieldGroup,
  FieldLabel,
  FieldSeparator,
  FieldSet,
  FieldLegend,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";

export type SubmissionDraft = {
  submitterName: string;
  submitterEmail: string;
  name: string;
  tagline: string;
  url: string;
  category: string;
  tags?: string;
  description?: string;
};

/**
 * The public "submit a tool" form. It checks the required fields, then hands
 * the draft to `onSubmit`. A rejected promise shows its message above the
 * button.
 */
export function SubmitForm({
  categories,
  onSubmit,
}: {
  categories: string[];
  onSubmit: (draft: SubmissionDraft) => Promise<void>;
}) {
  const [submitterName, setSubmitterName] = useState("");
  const [submitterEmail, setSubmitterEmail] = useState("");
  const [name, setName] = useState("");
  const [category, setCategory] = useState(categories[0] ?? "");
  const [url, setUrl] = useState("");
  const [tagline, setTagline] = useState("");
  const [tags, setTags] = useState("");
  const [description, setDescription] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (pending) return;
    if (!submitterName.trim() || !submitterEmail.trim() || !name.trim() || !url.trim()) {
      setError("Enter your name, your email, the tool name and the URL.");
      return;
    }
    setPending(true);
    setError(null);
    try {
      await onSubmit({
        submitterName: submitterName.trim(),
        submitterEmail: submitterEmail.trim(),
        name: name.trim(),
        tagline: tagline.trim(),
        url: url.trim(),
        category,
        tags: tags.trim() || undefined,
        description: description.trim() || undefined,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "The submission failed. Try again.");
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate>
      <FieldGroup>
        <FieldSet>
          <FieldLegend>About you</FieldLegend>
          <FieldDescription>Only the reviewer sees your name and email.</FieldDescription>
          <div className="grid gap-4 sm:grid-cols-2">
            <Field>
              <FieldLabel htmlFor="submitter-name">Your name</FieldLabel>
              <Input
                id="submitter-name"
                required
                autoComplete="name"
                value={submitterName}
                onChange={(event) => setSubmitterName(event.target.value)}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="submitter-email">Your email</FieldLabel>
              <Input
                id="submitter-email"
                type="email"
                required
                autoComplete="email"
                value={submitterEmail}
                onChange={(event) => setSubmitterEmail(event.target.value)}
              />
            </Field>
          </div>
        </FieldSet>
        <FieldSeparator />
        <FieldSet>
          <FieldLegend>The tool</FieldLegend>
          <div className="grid gap-4 sm:grid-cols-2">
            <Field>
              <FieldLabel htmlFor="tool-name">Name</FieldLabel>
              <Input
                id="tool-name"
                required
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="tool-category">Category</FieldLabel>
              <OptionSelect
                id="tool-category"
                value={category}
                options={categories.map((c) => ({ value: c, label: c }))}
                onValueChange={(next) => setCategory(next || category)}
              />
            </Field>
          </div>
          <Field>
            <FieldLabel htmlFor="tool-url">URL</FieldLabel>
            <Input
              id="tool-url"
              type="url"
              required
              inputMode="url"
              placeholder="https://"
              className="font-mono"
              value={url}
              onChange={(event) => setUrl(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="tool-tagline">One-line description</FieldLabel>
            <Input
              id="tool-tagline"
              placeholder="What the tool does, in one sentence."
              value={tagline}
              onChange={(event) => setTagline(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="tool-tags">Tags</FieldLabel>
            <Input
              id="tool-tags"
              placeholder="postgres, realtime, sync"
              className="font-mono"
              value={tags}
              onChange={(event) => setTags(event.target.value)}
            />
            <FieldDescription>Separate the tags with commas.</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="tool-notes">Notes for the reviewer</FieldLabel>
            <Textarea
              id="tool-notes"
              rows={3}
              value={description}
              onChange={(event) => setDescription(event.target.value)}
            />
          </Field>
        </FieldSet>
        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <Field orientation="horizontal">
          <Button type="submit" size="lg" disabled={pending}>
            {pending ? "Sending…" : "Send for review"}
          </Button>
        </Field>
      </FieldGroup>
    </form>
  );
}
