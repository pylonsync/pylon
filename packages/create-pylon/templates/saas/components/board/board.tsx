"use client";

import { useState } from "react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { ProjectMark, TaskProgress } from "@/components/task-ui";
import type { Project } from "@/lib/projects";
import { compareTasks, progressOf, TASK_STATUSES, type TaskRow, type TaskStatus } from "@/lib/tasks";
import { BoardColumn } from "./board-column";
import { TaskDialog, type BoardMember, type TaskDraft } from "./task-dialog";

/**
 * A project's task board: one column per status, and the dialogs to add,
 * edit, and delete a task. It renders from props;
 * `app/dashboard/board-view.tsx` supplies live data and runs the writes.
 */
export function Board({
  project,
  tasks,
  members,
  today,
  onSave,
  onStatus,
  onDelete,
}: {
  project: Project;
  /** The project's tasks. */
  tasks: TaskRow[];
  members: BoardMember[];
  today: string;
  /** Creates a task (no `task`) or saves one. */
  /** `changed` holds the fields an edit changed. */
  onSave: (draft: TaskDraft, task: TaskRow | undefined, changed: Partial<TaskDraft>) => Promise<void>;
  onStatus: (task: TaskRow, status: string) => void;
  /** Resolves to false when the delete failed. */
  /** Rejects when the delete failed; the dialog stays open. */
  onDelete: (task: TaskRow) => Promise<void>;
}) {
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editing, setEditing] = useState<TaskRow | null>(null);
  const [newStatus, setNewStatus] = useState<TaskStatus>("todo");
  const [deleting, setDeleting] = useState<TaskRow | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [expanded, setExpanded] = useState<Set<TaskStatus>>(() => new Set());
  const pr = progressOf(tasks);
  // A task that someone else deleted cannot be edited, so its dialog closes.
  const editable = editing === null || tasks.some((t) => t.id === editing.id);

  function add(status: TaskStatus) {
    setEditing(null);
    setNewStatus(status);
    setDialogOpen(true);
  }

  return (
    <div className="-mx-4 sm:-mx-6 md:-mx-8">
      <div className="flex flex-wrap items-start justify-between gap-4 px-4 sm:px-6 md:px-8">
        <div className="flex min-w-0 items-start gap-3">
          <ProjectMark name={project.name} className="mt-0.5 size-9 text-xs" />
          <div className="min-w-0">
            <h1 className="text-xl font-semibold tracking-tight [overflow-wrap:anywhere]">{project.name}</h1>
            {project.description ? (
              <p className="mt-0.5 max-w-xl text-sm text-muted-foreground [overflow-wrap:anywhere]">
                {project.description}
              </p>
            ) : null}
          </div>
        </div>
        <div className="flex w-full items-center gap-3 sm:w-auto">
          <TaskProgress percent={pr.percent} className="w-full sm:w-56" />
          <Button className="shrink-0" onClick={() => add("todo")}>
            <Plus data-icon="inline-start" />
            New task
          </Button>
        </div>
      </div>

      {/* Columns stack below md and sit side by side from md up, scrolling
          sideways inside this box when the panel is narrower than 880px. */}
      <div className="mt-6 pb-2 md:overflow-x-auto">
        <div className="grid grid-cols-1 gap-3 px-4 sm:px-6 md:min-w-[880px] md:grid-cols-4 md:px-8">
          {TASK_STATUSES.map((status) => (
            <BoardColumn
              key={status}
              status={status}
              tasks={tasks.filter((t) => t.status === status).sort(compareTasks)}
              expanded={expanded.has(status)}
              today={today}
              onExpand={() => setExpanded((prev) => new Set(prev).add(status))}
              onAdd={() => add(status)}
              onOpen={(t) => {
                setEditing(t);
                setDialogOpen(true);
              }}
              onStatus={onStatus}
            />
          ))}
        </div>
      </div>

      <TaskDialog
        open={editable && dialogOpen}
        task={editing}
        initialStatus={newStatus}
        members={members}
        today={today}
        onOpenChange={setDialogOpen}
        onSave={(draft, changed) => onSave(draft, editing ?? undefined, changed)}
        onDelete={(task) => {
          setDialogOpen(false);
          setDeleting(task);
          setDeleteOpen(true);
        }}
      />
      <ConfirmDialog
        open={deleteOpen}
        onOpenChange={setDeleteOpen}
        title="Delete this task?"
        description={deleting ? `“${deleting.title}” is deleted for everyone. You cannot undo this.` : ""}
        confirmLabel="Delete task"
        pendingLabel="Deleting…"
        onConfirm={() => (deleting ? onDelete(deleting) : Promise.resolve())}
      />
    </div>
  );
}
