"use client";

import { useState } from "react";
import { Link, callFn, db, useRouter, useSearchParams } from "@pylonsync/react";
import { ChevronRight, Clock, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { TaskBoard } from "@/components/task-board";
import { BoardSkeleton } from "@/components/board-skeleton";
import { BudgetBar } from "@/components/budget-bar";
import { Meter } from "@/components/meter";
import { OptionSelect } from "@/components/option-select";
import { ProjectActions } from "@/components/project-actions";
import { ProjectDialog, type ProjectDraft } from "@/components/project-dialog";
import { TaskDialog, type TaskDraft } from "@/components/task-dialog";
import { TaskSheet } from "@/components/task-sheet";
import { RequireAuth } from "@/components/require-auth";
import { DueDate } from "@/components/due-date";
import { calendarDay } from "@/lib/format";
import {
  PROJECT_STATUSES,
  TASK_STATUSES,
  duration,
  minutesForProject,
  progress,
} from "@/lib/work";
import { Workspace, type WorkspaceData } from "../../workspace";

const STATUS_OPTIONS = PROJECT_STATUSES.map((status) => ({ value: status.id, label: status.label }));

export function ProjectView({ projectId }: { projectId: string }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">
        {(data) => (
          // Keyed by id: moving to another project starts with closed dialogs.
          <ProjectDetail key={projectId} data={data} projectId={projectId} />
        )}
      </Workspace>
    </RequireAuth>
  );
}

function ProjectDetail({ data, projectId }: { data: WorkspaceData; projectId: string }) {
  const router = useRouter();
  // The open task is in the URL, `?task=<id>`. Opening and closing the sheet
  // change the URL, so ⌘K, a shared link and the Back button all agree.
  const openTaskId = useSearchParams().get("task");
  const [newTask, setNewTask] = useState(false);
  const [editing, setEditing] = useState(false);

  function setOpenTaskId(taskId: string | null) {
    router.push(taskId ? `/projects/${projectId}?task=${encodeURIComponent(taskId)}` : `/projects/${projectId}`);
  }

  const project = data.projects.find((p) => p.id === projectId);

  if (!project) {
    return (
      <>
        <PageHeader title="Project" />
        <EmptyState
          title={data.loading ? "Loading the project…" : "Project not found"}
          description={data.loading ? undefined : "Somebody deleted it, or the link is wrong."}
          action={
            data.loading ? undefined : (
              <Button size="sm" variant="secondary" render={<Link href="/" />}>
                Back to projects
              </Button>
            )
          }
        />
      </>
    );
  }

  const current = project;
  const tasks = data.tasks.filter((task) => task.projectId === current.id);
  const openTask = tasks.find((task) => task.id === openTaskId) ?? null;
  const logged = minutesForProject(current.id, data.entries);
  const p = progress(tasks);
  const members = [...data.users]
    .map((user) => ({ value: user.id, label: user.displayName || user.email }))
    .sort((a, b) => a.label.localeCompare(b.label));

  function moveTask(taskId: string, status: string) {
    // Through the mutation: the server computes the new position, so two
    // drags into one column at once do not collide.
    void reportFailure("The task did not move", () => callFn("moveTask", { taskId, status })).catch(
      () => {},
    );
  }

  async function createTask(draft: TaskDraft) {
    // Through the mutation: the server puts the task at the end of its column.
    await callFn("createTask", { projectId: current.id, ...draft });
    const column = TASK_STATUSES.find((s) => s.id === draft.status)?.label ?? draft.status;
    toast("Task added", { description: `${draft.title} (${column})` });
  }

  async function saveProject(draft: Partial<ProjectDraft>) {
    // Only the changed fields. Nothing changed means nothing to write.
    if (Object.keys(draft).length === 0) return;
    await db.update("Project", current.id, draft);
    toast("Project saved", { description: draft.name ?? current.name });
  }

  function setStatus(status: string) {
    void reportFailure("The status was not changed", async () => {
      await db.update("Project", current.id, { status });
      const label = PROJECT_STATUSES.find((s) => s.id === status)?.label ?? status;
      toast(`Project set to ${label.toLowerCase()}`, { description: current.name });
    }).catch(() => {});
  }

  function setAssignee(task: { id: string; title: string }, assigneeId: string | null) {
    void reportFailure("The assignee was not changed", async () => {
      await db.update("Task", task.id, { assigneeId, updatedAt: new Date().toISOString() });
      toast(assigneeId ? "Task assigned" : "Task unassigned", {
        description: assigneeId ? `${task.title} to ${data.memberName(assigneeId)}` : task.title,
      });
    }).catch(() => {});
  }

  async function logTime(minutes: number, note: string) {
    if (!openTask) return;
    await callFn("logTime", { taskId: openTask.id, minutes, ...(note ? { note } : {}) });
    toast(minutes < 0 ? "Correction logged" : "Time logged", {
      description: `${minutes < 0 ? "−" : ""}${duration(Math.abs(minutes))} on ${openTask.title}`,
    });
  }

  return (
    <>
      <PageHeader
        title={current.name}
        leading={
          <Link
            href="/"
            className="hidden items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
          >
            Projects
            <ChevronRight className="size-3.5" />
          </Link>
        }
      >
        <OptionSelect
          size="sm"
          aria-label="Project status"
          className="w-28 max-sm:hidden"
          value={current.status}
          options={STATUS_OPTIONS}
          onValueChange={(status) => status && status !== current.status && setStatus(status)}
        />
        <Button size="sm" onClick={() => setNewTask(true)}>
          <Plus />
          <span className="max-sm:sr-only">New task</span>
        </Button>
        <ProjectActions
          name={current.name}
          status={current.status}
          onEdit={() => setEditing(true)}
          onStatusChange={setStatus}
        />
      </PageHeader>

      <div className="grid shrink-0 gap-x-8 gap-y-3 border-b px-4 py-3 md:grid-cols-2 md:items-center md:px-5">
        <div className="min-w-0">
          <p className="truncate text-sm text-muted-foreground">
            {data.clientName(current.clientId) ?? "No client"}
            {calendarDay(current.dueDate) ? (
              <>
                {" · Due "}
                <DueDate value={current.dueDate} />
              </>
            ) : null}
          </p>
          <Meter className="mt-1.5" ratio={p.ratio ?? 0} label={`${p.done}/${p.total} tasks done`} />
        </div>
        <BudgetBar
          budgetMinutes={current.budgetMinutes}
          loggedMinutes={logged}
          hourlyRateCents={current.hourlyRateCents}
        />
      </div>

      <div className="min-h-0 flex-1">
        {data.loading ? (
          <BoardSkeleton />
        ) : tasks.length === 0 ? (
          <EmptyState
            icon={<Clock />}
            title="No tasks"
            description="Add a task. Drag it between columns as the work moves, and open it to log time."
            action={
              <Button size="sm" onClick={() => setNewTask(true)}>
                <Plus />
                New task
              </Button>
            }
          />
        ) : (
          <TaskBoard
            tasks={tasks}
            assigneeName={data.memberName}
            minutesFor={(taskId) => data.taskMinutes.get(taskId) ?? 0}
            onMove={moveTask}
            onOpen={setOpenTaskId}
          />
        )}
      </div>

      <TaskSheet
        task={openTask}
        entries={data.entries.filter((entry) => entry.taskId === openTask?.id)}
        members={members}
        memberName={data.memberName}
        onOpenChange={(open) => {
          if (!open) setOpenTaskId(null);
        }}
        onStatusChange={(status) => openTask && moveTask(openTask.id, status)}
        onAssigneeChange={(assigneeId) => openTask && setAssignee(openTask, assigneeId)}
        onLog={logTime}
      />

      <TaskDialog
        open={newTask}
        projectName={current.name}
        members={members}
        onOpenChange={setNewTask}
        onCreate={createTask}
      />

      <ProjectDialog
        open={editing}
        project={current}
        clients={data.clients}
        onOpenChange={setEditing}
        onSave={saveProject}
      />
    </>
  );
}
