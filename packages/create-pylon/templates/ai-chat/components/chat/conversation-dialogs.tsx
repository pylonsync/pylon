"use client";

import { useEffect, type Dispatch, type SetStateAction } from "react";
import type { ConversationRow } from "@/lib/chat";
import { ConfirmDialog } from "./confirm-dialog";
import type { ConversationAction } from "./conversation-menu";
import { RenameDialog } from "./rename-dialog";

/** The chat a rename or delete dialog is open for. */
export interface ConversationTarget {
  action: ConversationAction;
  id: string;
}

/**
 * The rename and delete dialogs for the chat in `target`. They live outside
 * the chat list, so they stay when a row moves in it. When the chat leaves
 * the list (deleted elsewhere, or a resync that empties the list for a
 * moment), `target` is cleared, so the dialog does not come back with the
 * row. A dialog that finishes late clears `target` only if it is still the
 * same target object, so it never closes a dialog opened after it.
 */
export function ConversationDialogs({
  conversations,
  target,
  onTargetChange,
  onRename,
  onDelete,
}: {
  conversations: ConversationRow[];
  target: ConversationTarget | null;
  onTargetChange: Dispatch<SetStateAction<ConversationTarget | null>>;
  // Both throw to keep their dialog open and show the error.
  onRename: (id: string, title: string) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
}) {
  const conversation = target ? conversations.find((c) => c.id === target.id) : undefined;
  const id = conversation?.id;
  const gone = target !== null && conversation === undefined;
  useEffect(() => {
    if (gone) onTargetChange((current) => (current === target ? null : current));
  }, [gone, target, onTargetChange]);
  const closeIf = (forTarget: ConversationTarget | null) => (open: boolean) => {
    if (!open) onTargetChange((current) => (current === forTarget ? null : current));
  };

  return (
    <>
      <RenameDialog
        key={`rename:${id ?? ""}`}
        open={target?.action === "rename" && id !== undefined}
        onOpenChange={closeIf(target)}
        title={conversation?.title ?? ""}
        onSave={async (title) => {
          if (id) await onRename(id, title);
        }}
      />
      <ConfirmDialog
        key={`delete:${id ?? ""}`}
        open={target?.action === "delete" && id !== undefined}
        onOpenChange={closeIf(target)}
        title="Delete this chat?"
        description={`“${conversation?.title || "New chat"}” and all of its messages are deleted. You cannot undo this.`}
        confirmLabel="Delete"
        pendingLabel="Deleting…"
        onConfirm={async () => {
          if (id) await onDelete(id);
        }}
      />
    </>
  );
}
