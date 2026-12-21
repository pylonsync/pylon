"use client";

import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { cn } from "@/lib/utils";
import { COMMENT_MAX } from "@/lib/social";

/** "Add a comment", with a Post button that shows once there is text. */
export function CommentForm({
  onSubmit,
  className,
  inputId,
}: {
  onSubmit: (text: string) => Promise<void>;
  className?: string;
  /** Lets a Comment button focus the field. */
  inputId?: string;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const value = text.trim();
    if (!value || busy) return;
    setBusy(true);
    try {
      await onSubmit(value);
      setText("");
    } catch {
      // The text stays. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className={cn("flex flex-col", className)}>
      <div className="flex items-center gap-2">
        <Input
          id={inputId}
          value={text}
          maxLength={COMMENT_MAX}
          placeholder="Add a comment…"
          aria-label="Add a comment"
          className="h-9 min-w-0 flex-1 border-0 bg-transparent px-0 shadow-none focus-visible:ring-0 dark:bg-transparent"
          onChange={(event) => setText(event.target.value)}
        />
        {text.trim() ? (
          <Button type="submit" variant="ghost" size="sm" disabled={busy} className="text-brand hover:text-foreground">
            Post
          </Button>
        ) : null}
      </div>
    </form>
  );
}
