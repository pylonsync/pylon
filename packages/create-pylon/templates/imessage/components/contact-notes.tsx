"use client";

import { useState } from "react";
import { MoreHorizontal, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ConfirmDialog } from "@/components/confirm-dialog";

export interface PanelNote {
  id: string;
  text: string;
  createdAt: string;
}

/** The facts the assistant saved about a contact. Each one has a menu with Delete. */
export function NoteList({ notes, onDelete }: { notes: PanelNote[]; onDelete: (id: string) => Promise<void> }) {
  const [deleting, setDeleting] = useState<PanelNote | null>(null);
  // The confirm closes when the assistant forgets the note meanwhile.
  const deletable = deleting !== null && notes.some((n) => n.id === deleting.id);
  return (
    <>
      <ul className="flex flex-col gap-0.5">
        {notes.map((note) => (
          <li key={note.id} className="group flex items-start gap-2 rounded-lg py-1 text-[13px] leading-snug">
            <span className="flex-1 pt-0.5">{note.text}</span>
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={`Actions for note: ${note.text}`}
                    className="text-muted-foreground"
                  />
                }
              >
                <MoreHorizontal />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="min-w-36">
                <DropdownMenuItem variant="destructive" onSelect={() => setDeleting(note)}>
                  <Trash2 />
                  Delete note
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </li>
        ))}
      </ul>
      <ConfirmDialog
        // One instance per note, so a pending delete never shows on another one.
        key={deleting?.id ?? "none"}
        open={deletable}
        onOpenChange={(open) => {
          // A delete that finishes late clears only its own note.
          const id = deleting?.id;
          if (!open) setDeleting((current) => (current?.id === id ? null : current));
        }}
        title="Delete this note?"
        description={
          <>
            This deletes the saved note “{deleting?.text}”. Earlier messages in the conversation stay. You cannot
            undo this.
          </>
        }
        confirmLabel="Delete"
        pendingLabel="Deleting…"
        onConfirm={async () => {
          if (deleting) await onDelete(deleting.id);
        }}
      />
    </>
  );
}
