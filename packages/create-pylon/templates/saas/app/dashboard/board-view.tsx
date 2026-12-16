"use client";

import { useEffect, useRef, useState } from "react";
import { callFn } from "@pylonsync/react";
import { listOrgMembers, type OrgMember } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { Board } from "@/components/board/board";
import type { BoardMember, TaskDraft } from "@/components/board/task-dialog";
import { errorText } from "@/lib/errors";
import { personName } from "@/lib/names";
import { reportFailure } from "@/lib/report-failure";
import type { Project } from "@/lib/projects";
import type { TaskRow } from "@/lib/tasks";
import { useLiveRows, usePreview } from "@/lib/use-live";

/**
 * A project's board with live tasks. Tasks start from the server render and
 * stay live, so a change made in another tab or by a teammate moves the card
 * within a second. Writes go through createTask, updateTask, and deleteTask,
 * which check membership against the task's own workspace. Inside
 * <StaticRows> the writes change a local copy instead.
 */
export function BoardView({
  tenantId,
  project,
  tasks: initialTasks,
  today,
}: {
  tenantId: string;
  project: Project;
  tasks: TaskRow[];
  today: string;
}) {
  const preview = usePreview();
  const live = useLiveRows<TaskRow>("Task", initialTasks, tenantId);
  const nextPreviewId = useRef(0);
  const [previewTasks, setPreviewTasks] = useState<TaskRow[]>(initialTasks);
  useEffect(() => setPreviewTasks(initialTasks), [initialTasks]);
  const tasks = (preview ? previewTasks : live).filter((t) => t.projectId === project.id);
  const [members, setMembers] = useState<BoardMember[]>([]);

  // Names for the assignee picker. The roster endpoint joins each member's
  // email and name on the server. A fixture preview has no workspace to read.
  useEffect(() => {
    if (preview) return;
    let alive = true;
    reportFailure("The members did not load", () => listOrgMembers(tenantId))
      .then((rows: OrgMember[]) => {
        if (alive) setMembers(rows.map((m) => ({ userId: m.user_id, name: personName({ name: m.name, email: m.email }) })));
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [tenantId, preview]);

  const doneAt = (status: string) => (status === "done" ? `${today}T12:00:00Z` : null);

  async function setStatus(task: TaskRow, status: string) {
    if (status === task.status) return;
    if (preview) {
      setPreviewTasks((prev) =>
        prev.map((row) => (row.id === task.id ? { ...row, status, completedAt: doneAt(status) } : row)),
      );
      return;
    }
    await reportFailure("The status did not change", () => callFn("updateTask", { taskId: task.id, status }));
  }

  async function save(draft: TaskDraft, task: TaskRow | undefined, changed: Partial<TaskDraft>) {
    if (preview) {
      const assigneeName = draft.assigneeId
        ? members.find((m) => m.userId === draft.assigneeId)?.name ??
          (draft.assigneeId === task?.assigneeId ? task?.assigneeName : null) ??
          null
        : null;
      const fields = {
        title: draft.title,
        status: draft.status,
        priority: draft.priority,
        assigneeId: draft.assigneeId || null,
        assigneeName,
        dueDate: draft.dueDate || null,
        completedAt: doneAt(draft.status),
      };
      setPreviewTasks((prev) =>
        task
          ? prev.map((row) => (row.id === task.id ? { ...row, ...fields } : row))
          : [
              {
                id: `preview-task-${++nextPreviewId.current}`,
                orgId: tenantId,
                projectId: project.id,
                createdAt: `${today}T12:00:00Z`,
                ...fields,
              },
              ...prev,
            ],
      );
      return;
    }
    try {
      if (task) {
        // Only the fields the person changed, so a save does not undo an
        // edit made in another tab while the dialog was open.
        if (Object.keys(changed).length > 0) await callFn("updateTask", { taskId: task.id, ...changed });
      } else {
        await callFn("createTask", {
          projectId: project.id,
          title: draft.title,
          status: draft.status,
          priority: draft.priority,
          ...(draft.assigneeId ? { assigneeId: draft.assigneeId } : {}),
          ...(draft.dueDate ? { dueDate: draft.dueDate } : {}),
        });
        toast("Task created");
      }
    } catch (err) {
      throw new Error(errorText(err));
    }
  }

  async function remove(task: TaskRow) {
    if (preview) {
      setPreviewTasks((prev) => prev.filter((row) => row.id !== task.id));
      return;
    }
    await reportFailure("The task was not deleted", () => callFn("deleteTask", { taskId: task.id }));
    toast("Task deleted");
  }

  return (
    <Board
      project={project}
      tasks={tasks}
      members={members}
      today={today}
      onSave={save}
      onStatus={(t, s) => void setStatus(t, s).catch(() => {})}
      onDelete={remove}
    />
  );
}
