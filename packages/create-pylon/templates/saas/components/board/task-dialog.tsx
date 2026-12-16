"use client";

import { useState, type FormEvent } from "react";
import { Trash2 } from "lucide-react";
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
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { OptionSelect } from "@/components/option-select";
import {
  PRIORITY_LABEL,
  STATUS_LABEL,
  TASK_PRIORITIES,
  TASK_STATUSES,
  type TaskRow,
  type TaskStatus,
} from "@/lib/tasks";
import { changedFields } from "@/lib/changes";
import { DueDatePicker } from "./due-date-picker";

export interface BoardMember {
  userId: string;
  name: string;
}

export interface TaskDraft {
  title: string;
  status: string;
  priority: string;
  /** "" for nobody. */
  assigneeId: string;
  /** `YYYY-MM-DD`, or "" for none. */
  dueDate: string;
}

const STATUS_OPTIONS = TASK_STATUSES.map((s) => ({ value: s, label: STATUS_LABEL[s] }));
const PRIORITY_OPTIONS = TASK_PRIORITIES.map((p) => ({ value: p, label: PRIORITY_LABEL[p] }));

/**
 * Creates a task (no `task`) or edits one. `onSave` gets the whole draft and
 * the fields that differ from the values the form opened with; an edit sends
 * only those. The dialog closes when `onSave` resolves, and shows the error
 * when it throws.
 * Delete asks the parent, which confirms first.
 */
export function TaskDialog({
  open,
  task,
  initialStatus,
  members,
  today,
  onOpenChange,
  onSave,
  onDelete,
}: {
  open: boolean;
  task?: TaskRow | null;
  initialStatus: TaskStatus;
  members: BoardMember[];
  today: string;
  onOpenChange: (open: boolean) => void;
  onSave: (draft: TaskDraft, changed: Partial<TaskDraft>) => Promise<void>;
  onDelete: (task: TaskRow) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        {open ? (
          <TaskForm
            task={task ?? undefined}
            initialStatus={initialStatus}
            members={members}
            today={today}
            onSave={async (draft, changed) => {
              await onSave(draft, changed);
              onOpenChange(false);
            }}
            onDelete={task ? () => onDelete(task) : undefined}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

/** The task fields. Exported for tests. */
export function TaskForm({
  task,
  initialStatus = "todo",
  members,
  today,
  onSave,
  onDelete,
}: {
  task?: TaskRow;
  initialStatus?: TaskStatus;
  members: BoardMember[];
  today: string;
  onSave: (draft: TaskDraft, changed: Partial<TaskDraft>) => Promise<void>;
  onDelete?: () => void;
}) {
  // The values the form opened with. A later change to the task from another
  // tab does not move them.
  const [initial] = useState<TaskDraft>(() => ({
    title: task?.title ?? "",
    status: task?.status ?? initialStatus,
    priority: task?.priority ?? "none",
    assigneeId: task?.assigneeId ?? "",
    dueDate: task?.dueDate ?? "",
  }));
  const [title, setTitle] = useState(initial.title);
  const [status, setStatus] = useState<string>(initial.status);
  const [priority, setPriority] = useState<string>(initial.priority);
  const [assigneeId, setAssigneeId] = useState(initial.assigneeId);
  const [dueDate, setDueDate] = useState(initial.dueDate);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Keep the current assignee in the list before the roster loads.
  const people =
    task?.assigneeId && !members.some((m) => m.userId === task.assigneeId)
      ? [{ userId: task.assigneeId, name: task.assigneeName || "Member" }, ...members]
      : members;
  const assigneeOptions = people.map((m) => ({ value: m.userId, label: m.name }));

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!title.trim()) return;
    setPending(true);
    setError(null);
    try {
      const draft = { title: title.trim(), status, priority, assigneeId, dueDate };
      await onSave(draft, changedFields(initial, draft));
    } catch (err) {
      setError(err instanceof Error ? err.message : "The task was not saved. Try again.");
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-4">
      <DialogHeader>
        <DialogTitle>{task ? "Edit task" : "New task"}</DialogTitle>
        <DialogDescription className="sr-only">Title, status, priority, assignee, and due date.</DialogDescription>
      </DialogHeader>
      <FieldGroup>
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="task-title">Title</FieldLabel>
          <Input
            id="task-title"
            autoFocus
            required
            maxLength={200}
            placeholder="Write the launch email"
            value={title}
            aria-invalid={error ? true : undefined}
            onChange={(event) => setTitle(event.target.value)}
          />
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
        <div className="grid gap-4 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="task-status">Status</FieldLabel>
            <OptionSelect id="task-status" value={status} options={STATUS_OPTIONS} onValueChange={(v) => setStatus(v || "todo")} />
          </Field>
          <Field>
            <FieldLabel htmlFor="task-priority">Priority</FieldLabel>
            <OptionSelect
              id="task-priority"
              value={priority}
              options={PRIORITY_OPTIONS}
              onValueChange={(v) => setPriority(v || "none")}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="task-assignee">Assignee</FieldLabel>
            <OptionSelect
              id="task-assignee"
              value={assigneeId}
              options={assigneeOptions}
              placeholder="Unassigned"
              clearLabel="Clear the assignee"
              onValueChange={setAssigneeId}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="task-due">Due date</FieldLabel>
            <DueDatePicker id="task-due" value={dueDate} today={today} onChange={setDueDate} />
          </Field>
        </div>
      </FieldGroup>
      <DialogFooter className="sm:justify-between">
        {onDelete ? (
          <Button type="button" variant="ghost" className="text-destructive hover:text-destructive" onClick={onDelete}>
            <Trash2 data-icon="inline-start" />
            Delete task
          </Button>
        ) : (
          <span className="max-sm:hidden" />
        )}
        <div className="flex flex-col-reverse gap-2 sm:flex-row">
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="submit" disabled={pending || !title.trim()}>
            {pending ? "Saving…" : task ? "Save changes" : "Create task"}
          </Button>
        </div>
      </DialogFooter>
    </form>
  );
}
