"use client";

import { useEffect, useRef } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import { Textarea } from "@/components/ui/textarea";
import { NoteToolbar } from "@/components/note-toolbar";
import type { NoteRow, NoteText } from "@/lib/notes";
import { useAutosave, type SaveResult } from "@/lib/use-autosave";

interface NoteEditorProps {
  note: NoteRow;
  now: Date;
  /** Saves the changed fields. Rejects when the save fails. */
  onSave: (patch: Partial<NoteText>) => Promise<SaveResult>;
  onPinnedChange: (pinned: boolean) => void;
  /** Copies the note. Gets the text on screen, unsaved changes included. */
  onDuplicate: (text: NoteText) => Promise<void>;
  /** Deletes the note. Gets the text on screen, unsaved changes included, for Undo. */
  onDelete: (text: NoteText) => void;
  /** Milliseconds after the last keystroke before a save. */
  saveDelay?: number;
}

/**
 * The title and the body of one note, with autosave. Mount it with
 * `key={note.id}`, so each note gets its own editor state and the old note
 * saves when the route changes.
 */
export function NoteEditor({ note, now, onSave, onPinnedChange, onDuplicate, onDelete, saveDelay }: NoteEditorProps) {
  const { draft, state, change, focus, blur, flush, discard } = useAutosave({
    remote: { title: note.title ?? "", body: note.body ?? "" },
    onSave,
    delay: saveDelay,
  });
  const titleRef = useRef<HTMLTextAreaElement>(null);
  const bodyRef = useRef<HTMLTextAreaElement>(null);

  // A new, empty note opens with the cursor in the title.
  useEffect(() => {
    if (!note.title && !note.body) titleRef.current?.focus();
  }, []);

  return (
    <article className="flex min-h-full flex-col">
      <NoteToolbar
        pinned={note.pinned}
        editedAt={note.updatedAt ?? note.createdAt ?? null}
        now={now}
        saveState={state}
        onPinnedChange={onPinnedChange}
        onDuplicate={async () => {
          // The copy gets the text on screen, also when a save of it is
          // still on its way or failed.
          const text = draft;
          void flush();
          await onDuplicate(text);
        }}
        onDelete={() => {
          discard();
          onDelete(draft);
        }}
      />
      <div className="mx-auto flex w-full max-w-[68ch] flex-1 flex-col gap-2 px-5 pt-6 pb-24 md:px-10 md:pt-10">
        {/* A one-line field that wraps a long title instead of scrolling it. */}
        <Textarea
          ref={titleRef}
          rows={1}
          value={draft.title}
          // A pasted line break becomes a space.
          onChange={(e) => change("title", e.target.value.replace(/\r?\n/g, " "))}
          onFocus={() => focus("title")}
          onBlur={() => blur("title")}
          onKeyDown={(e) => {
            // Enter moves to the body. Not while an input method composes text.
            if (e.key === "Enter" && !e.nativeEvent.isComposing) {
              e.preventDefault();
              bodyRef.current?.focus();
            }
          }}
          placeholder="Title"
          aria-label="Title"
          maxLength={500}
          className="min-h-0 resize-none rounded-none border-0 bg-transparent px-0 py-1 text-2xl leading-tight font-semibold tracking-tight shadow-none [overflow-wrap:anywhere] focus-visible:ring-0 md:text-2xl dark:bg-transparent"
        />
        <Textarea
          ref={bodyRef}
          value={draft.body}
          onChange={(e) => change("body", e.target.value)}
          onFocus={() => focus("body")}
          onBlur={() => blur("body")}
          placeholder="Write something…"
          aria-label="Note"
          className="min-h-[50dvh] flex-1 resize-none rounded-none border-0 bg-transparent px-0 py-1 text-base leading-7 shadow-none [overflow-wrap:anywhere] focus-visible:ring-0 md:text-base dark:bg-transparent"
        />
      </div>
    </article>
  );
}

/** The editor's shape, shown while the note loads. */
export function NoteEditorSkeleton() {
  return (
    <div aria-hidden="true" className="flex flex-col">
      <div className="h-12 border-b" />
      <div className="mx-auto flex w-full max-w-[68ch] flex-col gap-4 px-5 pt-6 md:px-10 md:pt-10">
        <Skeleton className="h-8 w-1/2" />
        <Skeleton className="h-4 w-full" />
        <Skeleton className="h-4 w-11/12" />
        <Skeleton className="h-4 w-3/4" />
      </div>
    </div>
  );
}
