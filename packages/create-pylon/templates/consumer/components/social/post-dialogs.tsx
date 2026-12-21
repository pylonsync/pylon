"use client";

import { createContext, useContext, useState, type ReactNode } from "react";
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
import { Input } from "@/components/ui/input";
import type { DeleteTarget } from "@/lib/social-view";
import { ConfirmDialog } from "./confirm-dialog";

type PostDialogsApi = {
  requestDelete: (target: DeleteTarget) => void;
  showLink: (url: string) => void;
};

const PostDialogsContext = createContext<PostDialogsApi | null>(null);

/** Opens the delete confirmation and the copy-link dialog. Needs PostDialogsProvider. */
export function usePostDialogs(): PostDialogsApi {
  const api = useContext(PostDialogsContext);
  if (!api) throw new Error("usePostDialogs needs a PostDialogsProvider above it.");
  return api;
}

const DELETE_COPY = {
  post: {
    title: "Delete this post?",
    description: "The photo goes away for everyone. Its likes, comments and saves go away too.",
  },
  comment: { title: "Delete this comment?", description: "The comment goes away for everyone." },
} as const;

/**
 * The dialogs that act on a post. They live above the pages, so a dialog
 * keeps its target when the row goes away or the page changes. The delete
 * confirmation stores the id it opened for and deletes that id.
 */
export function PostDialogsProvider({
  onDelete,
  children,
}: {
  onDelete: (target: DeleteTarget) => Promise<void>;
  children: ReactNode;
}) {
  const [target, setTarget] = useState<DeleteTarget | null>(null);
  const [link, setLink] = useState<string | null>(null);
  // The copy of the last target, so the text stays while the dialog closes.
  const [shown, setShown] = useState<DeleteTarget | null>(null);
  const [api] = useState<PostDialogsApi>(() => ({
    requestDelete: (next) => {
      setShown(next);
      setTarget(next);
    },
    showLink: setLink,
  }));
  const copy = DELETE_COPY[(target ?? shown)?.kind ?? "post"];

  return (
    <PostDialogsContext.Provider value={api}>
      {children}
      <ConfirmDialog
        open={target !== null}
        title={copy.title}
        description={copy.description}
        // Clear the target only if it is still the one this dialog opened for.
        onOpenChange={(open) => (open ? null : setTarget((current) => (current === target ? null : current)))}
        onConfirm={async () => {
          if (target) await onDelete(target);
        }}
      />
      <Dialog open={link !== null} onOpenChange={(open) => (open ? null : setLink(null))}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>Copy the link</DialogTitle>
            <DialogDescription>The browser did not copy the link. Select the link and copy it.</DialogDescription>
          </DialogHeader>
          <Input
            readOnly
            aria-label="Link to the post"
            value={link ?? ""}
            onFocus={(event) => event.currentTarget.select()}
            autoFocus
          />
          <DialogFooter>
            <DialogClose render={<Button variant="outline" />}>Close</DialogClose>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </PostDialogsContext.Provider>
  );
}

/** Copies text to the clipboard. False when the browser has no clipboard or refuses. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
