"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { ArrowLeft, Copy, MoreHorizontal, Pin, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Toggle } from "@/components/ui/toggle";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { fullTime, relativeTime } from "@/lib/relative-time";
import type { SaveState } from "@/lib/use-autosave";

const SAVE_TEXT: Record<SaveState, string | null> = {
  idle: null,
  saving: "Saving…",
  saved: "Saved",
  queued: "Saved on this device",
  failed: "Not saved",
};

interface NoteToolbarProps {
  pinned: boolean;
  editedAt: string | null;
  now: Date;
  saveState: SaveState;
  onPinnedChange: (pinned: boolean) => void;
  onDuplicate: () => Promise<void>;
  onDelete: () => void;
}

/** The bar above the editor: back (phones), save state, edit time, Pin, and a menu with Duplicate and Delete. */
export function NoteToolbar({ pinned, editedAt, now, saveState, onPinnedChange, onDuplicate, onDelete }: NoteToolbarProps) {
  const [duplicating, setDuplicating] = useState(false);
  const saveText = SAVE_TEXT[saveState];
  const edited = relativeTime(editedAt, now);

  return (
    <div className="sticky top-0 z-10 flex h-12 shrink-0 items-center gap-2 border-b bg-background/95 px-2 backdrop-blur supports-[backdrop-filter]:bg-background/80 md:px-4">
      <Button variant="ghost" size="icon" className="md:hidden" aria-label="All notes" render={<Link href="/" />}>
        <ArrowLeft />
      </Button>
      <p className="flex min-w-0 flex-1 items-center gap-2 text-xs text-muted-foreground">
        {edited ? (
          <time dateTime={editedAt ?? undefined} title={fullTime(editedAt)} className="truncate">
            Edited {edited === "Just now" || edited === "Yesterday" ? edited.toLowerCase() : edited}
          </time>
        ) : null}
        <span
          role="status"
          className={saveState === "failed" ? "shrink-0 font-medium text-destructive" : "shrink-0"}
        >
          {saveText ? `· ${saveText}` : null}
        </span>
      </p>
      <Tooltip>
        <TooltipTrigger
          render={
            <Toggle
              pressed={pinned}
              onPressedChange={onPinnedChange}
              aria-label={pinned ? "Unpin the note" : "Pin the note"}
            />
          }
        >
          <Pin className={pinned ? "fill-current" : undefined} />
        </TooltipTrigger>
        <TooltipContent>{pinned ? "Unpin" : "Pin to the top"}</TooltipContent>
      </Tooltip>
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label="Note actions" />}>
          <MoreHorizontal />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem
            disabled={duplicating}
            onSelect={() => {
              setDuplicating(true);
              // A failure shows a toast from onDuplicate.
              onDuplicate()
                .catch(() => {})
                .finally(() => setDuplicating(false));
            }}
          >
            <Copy />
            Duplicate
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem variant="destructive" onSelect={onDelete}>
            <Trash2 />
            Delete
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}
