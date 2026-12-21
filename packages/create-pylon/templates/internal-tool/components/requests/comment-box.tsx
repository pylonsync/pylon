"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import { LIMITS } from "@/lib/requests";

/** Add a comment to a request. The text stays when the server refuses it. */
export function CommentBox({ onComment }: { onComment: (text: string) => Promise<void> }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!text.trim() || busy) return;
    setBusy(true);
    setError(null);
    const sent = text;
    try {
      await onComment(sent.trim());
      // Text typed while the comment was on its way stays in the box.
      setText((current) => (current === sent ? "" : current));
    } catch (err) {
      setError(err instanceof Error ? err.message : "The comment was not added. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-2">
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor="comment-text" className="sr-only">
          Comment
        </FieldLabel>
        <Textarea
          id="comment-text"
          rows={2}
          maxLength={LIMITS.comment}
          placeholder="Add a comment"
          aria-invalid={error ? true : undefined}
          value={text}
          onChange={(event) => {
            setText(event.target.value);
            setError(null);
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
              event.preventDefault();
              event.currentTarget.form?.requestSubmit();
            }
          }}
        />
        {error ? <FieldError>{error}</FieldError> : null}
      </Field>
      <div className="flex justify-end">
        <Button type="submit" size="sm" disabled={busy || !text.trim()}>
          {busy ? "Adding…" : "Comment"}
        </Button>
      </div>
    </form>
  );
}
