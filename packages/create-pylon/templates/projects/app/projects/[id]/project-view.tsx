"use client";

import React, { useState } from "react";
import { Link, callFn, db, useRouter } from "@pylonsync/react";
import { ChevronRight, Clock, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { TaskBoard } from "@/components/task-board";
import { BoardSkeleton } from "@/components/board-skeleton";
import { BudgetBar } from "@/components/budget-bar";
import { Meter } from "@/components/meter";
import { TimeDialog } from "@/components/time-dialog";
import { PROJECT_STATUSES, minutesForProject, progress } from "@/lib/work";
import { RequireAuth } from "@/components/require-auth";
import { Workspace } from "../../workspace";

export function ProjectView({
  projectId,
}: {
  projectId: string;
}) {
  const router = useRouter();
  const [newTask, setNewTask] = useState("");
  const [timeFor, setTimeFor] = useState<{ id: string; title: string } | null>(null);

  return (
    <RequireAuth>
      <Workspace pathname="/">
      {(data) => {
        const project = data.projects.find((p) => p.id === projectId);

        if (!project) {
          return (
            <>
              <PageHeader title="Project" />
              <EmptyState
                title={data.loading ? "Loading project…" : "Project not found"}
                description={
                  data.loading ? undefined : "It may have been deleted, or the link is wrong."
                }
                action={
                  data.loading ? undefined : (
                    <Button size="sm" variant="secondary" render={<Link href="/" />}>Back to projects</Button>
                  )
                }
              />
            </>
          );
        }

        // Captured after the guard above: TypeScript's narrowing doesn't reach
        // into the nested handler, and widening the check would hide a real bug.
        const current = project;
        const tasks = data.tasks.filter((task) => task.projectId === current.id);
        const logged = minutesForProject(current.id, data.entries);
        const p = progress(tasks);

        async function addTask(event: React.FormEvent) {
          event.preventDefault();
          const title = newTask.trim();
          if (!title) return;
          setNewTask("");
          try {
            await db.insert("Task", {
              projectId: current.id,
              title,
              status: "todo",
              position: tasks.filter((t) => t.status === "todo").length,
            });
          } catch (err) {
            // The server refused the write and rolled the row back. Put the
            // title back unless the user has typed something new.
            setNewTask((current) => current || title);
            console.error(err);
          }
        }

        return (
          <>
            <PageHeader
              title={project.name}
              leading={
                <Link
                  href="/"
                  className="hidden items-center gap-1 text-[13px] text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
                >
                  Projects
                  <ChevronRight className="size-3.5" />
                </Link>
              }
            >
              <div className="w-28 md:w-32">
                <Select
                  aria-label="Project status"
                  value={project.status}
                  className="h-8 md:h-7.5"
                  onValueChange={(value) =>
                    db.update("Project", project.id, {
                      status: value,
                    }).catch(console.warn)}
                  items={PROJECT_STATUSES.map((s) => ({
                    value: s.id,
                    label: s.label,
                  }))}
                />
              </div>
            </PageHeader>

            <div className="grid shrink-0 gap-x-8 gap-y-3 border-b border-border px-4 py-3 md:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] md:items-center md:px-5">
              <div className="min-w-0">
                <p className="truncate text-[12.5px] text-muted-foreground">
                  {data.clientName(project.clientId) ?? "No client"}
                  {project.dueDate
                    ? ` · due ${new Date(project.dueDate).toLocaleDateString("en-US", { month: "short", day: "numeric" })}`
                    : ""}
                </p>
                <Meter
                  className="mt-1.5"
                  ratio={p.ratio ?? 0}
                  label={`${p.done}/${p.total} tasks done`}
                />
              </div>
              <BudgetBar
                budgetMinutes={project.budgetMinutes}
                loggedMinutes={logged}
                hourlyRateCents={project.hourlyRateCents}
              />
              <form onSubmit={addTask} className="flex items-center gap-2">
                <Input
                  aria-label="New task"
                  placeholder="Add a task…"
                  value={newTask}
                  onChange={(event) => setNewTask(event.target.value)}
                  className="h-9 flex-1 md:h-8 md:w-52"
                />
                <Button type="submit" size="sm" className="h-9 md:h-8" disabled={!newTask.trim()}>
                  <Plus />
                  <span className="sr-only">Add task</span>
                </Button>
              </form>
            </div>

            <div className="min-h-0 flex-1">
              {data.loading ? (
                <BoardSkeleton />
              ) : tasks.length === 0 ? (
                <EmptyState
                  icon={<Clock />}
                  title="No tasks yet"
                  description="Add the first one above. Drag it between columns as it moves, and log time against it from the card."
                />
              ) : (
                <TaskBoard
                  tasks={tasks}
                  assigneeName={data.memberName}
                  minutesFor={(taskId) => data.taskMinutes.get(taskId) ?? 0}
                  onMove={(taskId, status) => {
                    // Through the mutation: the new position is computed
                    // server-side so two simultaneous drags don't collide.
                    void callFn("moveTask", { taskId, status });
                  }}
                  onOpen={(taskId) => {
                    const task = tasks.find((t) => t.id === taskId);
                    if (task) setTimeFor({ id: task.id, title: task.title });
                  }}
                />
              )}
            </div>

            <TimeDialog
              open={timeFor !== null}
              taskTitle={timeFor?.title ?? ""}
              status={tasks.find((t) => t.id === timeFor?.id)?.status}
              onMove={(status) => {
                if (timeFor) void callFn("moveTask", { taskId: timeFor.id, status });
              }}
              onOpenChange={(open) => {
                if (!open) setTimeFor(null);
              }}
              onLog={(minutes, note) =>
                callFn("logTime", {
                  taskId: timeFor?.id ?? "",
                  minutes,
                  ...(note ? { note } : {}),
                })
              }
            />
          </>
        );
      }}
      </Workspace>
    </RequireAuth>
  );
}
