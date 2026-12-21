"use client";

import { useState, type FormEvent, type ReactNode } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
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
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

/**
 * Edit the title of a todo. The form unmounts when the dialog closes, so each
 * open starts from the saved title. Until the person types, the input shows
 * the saved title, also when another tab changes it.
 */
export function EditTodoDialog({
  title,
  open,
  onOpenChange,
  onSave,
}: {
  title: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSave: (title: string) => Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Edit todo</DialogTitle>
          <DialogDescription>The change syncs to every open tab.</DialogDescription>
        </DialogHeader>
        {open ? <EditTodoForm initial={title} onSave={onSave} /> : null}
      </DialogContent>
    </Dialog>
  );
}

function EditTodoForm({
  initial,
  onSave,
}: {
  initial: string;
  onSave: (title: string) => Promise<void>;
}) {
  // null until the person types.
  const [draft, setDraft] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const title = draft ?? initial;
  const value = title.trim();
  const canSave = value.length > 0 && value !== initial && !busy;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSave) return;
    setBusy(true);
    try {
      await onSave(value);
    } catch {
      // The caller shows the error. The draft stays for another try.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="todo-title">Title</FieldLabel>
          <Input
            id="todo-title"
            autoFocus
            required
            autoComplete="off"
            value={title}
            onChange={(event) => setDraft(event.target.value)}
          />
        </Field>
      </FieldGroup>
      <DialogFooter>
        <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
        <Button type="submit" disabled={!canSave}>
          {busy ? "Saving…" : "Save"}
        </Button>
      </DialogFooter>
    </form>
  );
}

/**
 * Ask before an action that cannot be undone. The dialog stays open until
 * `onConfirm` finishes, and the person cannot close it during that time. If
 * it rejects, the dialog stays open and the caller reports the error.
 */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  quote,
  action,
  pendingAction,
  onConfirm,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description: ReactNode;
  /** Text the person typed, shown above the description and cut to a few lines. */
  quote?: string;
  action: string;
  pendingAction: string;
  onConfirm: () => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  return (
    <AlertDialog
      open={open}
      // The dialog stays open until onConfirm finishes. Escape does not close
      // it during that time.
      onOpenChange={(next) => {
        if (!next && pending) return;
        onOpenChange(next);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader className="min-w-0">
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>
            {/* A title can be a pasted paragraph, so the quote is cut to a
                few lines and the buttons stay on screen. */}
            {quote !== undefined ? (
              <span className="mb-1 line-clamp-4 [overflow-wrap:anywhere]">“{quote}”</span>
            ) : null}
            <span className="block [overflow-wrap:anywhere]">{description}</span>
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={pending}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={pending}
            onClick={async () => {
              setPending(true);
              try {
                await onConfirm();
                onOpenChange(false);
              } catch {
                // The caller reports the error.
              } finally {
                setPending(false);
              }
            }}
          >
            {pending ? pendingAction : action}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
