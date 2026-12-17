"use client";

import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { ConfirmDialog } from "@/components/confirm-dialog";

export interface PanelReminder {
  id: string;
  text: string;
  dueAt: string;
  status: string;
}

function dueLabel(iso: string): string {
  return new Date(iso).toLocaleString("en-US", {
    weekday: "short",
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

/** The reminders the assistant set for a contact. A scheduled one can be cancelled. */
export function ReminderList({
  reminders,
  onCancel,
}: {
  reminders: PanelReminder[];
  onCancel: (id: string) => Promise<void>;
}) {
  const [cancelling, setCancelling] = useState<PanelReminder | null>(null);
  // The confirm closes when the reminder is sent or cancelled meanwhile.
  const cancellable = cancelling !== null && reminders.some((r) => r.id === cancelling.id && r.status === "scheduled");
  return (
    <>
      <ul className="flex flex-col gap-2">
        {reminders.map((r) => (
          <li key={r.id}>
            <Item variant="outline" size="sm" className="bg-background px-2.5 py-2">
              <ItemContent>
                <ItemDescription className="text-[12px] font-medium">
                  {dueLabel(r.dueAt)}
                  {r.status !== "scheduled" ? ` · ${r.status}` : ""}
                </ItemDescription>
                <ItemTitle className="text-[13px] font-normal leading-snug">{r.text}</ItemTitle>
              </ItemContent>
              {r.status === "scheduled" ? (
                <ItemActions>
                  <Button variant="outline" size="xs" onClick={() => setCancelling(r)}>
                    Cancel
                  </Button>
                </ItemActions>
              ) : null}
            </Item>
          </li>
        ))}
      </ul>
      <ConfirmDialog
        // One instance per reminder, so a pending cancel never shows on another one.
        key={cancelling?.id ?? "none"}
        open={cancellable}
        onOpenChange={(open) => {
          // A cancel that finishes late clears only its own reminder.
          const id = cancelling?.id;
          if (!open) setCancelling((current) => (current?.id === id ? null : current));
        }}
        title="Cancel this reminder?"
        description={
          <>
            The assistant does not send “{cancelling?.text}”. You cannot undo this.
          </>
        }
        confirmLabel="Cancel reminder"
        pendingLabel="Cancelling…"
        onConfirm={async () => {
          if (cancelling) await onCancel(cancelling.id);
        }}
      />
    </>
  );
}
