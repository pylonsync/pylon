"use client";

import { useState } from "react";
import { FolderArchive, FolderPlus, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { EmptyState } from "@/components/empty-state";
import { formatCount, plural } from "@/lib/format";
import { projectsIn, projectView, type Project, type ProjectView } from "@/lib/projects";
import type { TaskRow } from "@/lib/tasks";
import { cn } from "@/lib/utils";
import { ProjectDialog, type ProjectDraft } from "./project-dialog";
import { PROJECT_GRID, ProjectRow } from "./project-row";
import { UpgradeDialog } from "./upgrade-dialog";

const VIEWS: { value: ProjectView; label: string }[] = [
  { value: "active", label: "Active" },
  { value: "archived", label: "Archived" },
];

/**
 * The Projects page: Active and Archived tabs with counts, a row menu per
 * project, and the create, edit, delete, and upgrade dialogs. It renders
 * from props; `app/dashboard/projects-view.tsx` runs the writes.
 */
export function ProjectsPage({
  projects,
  tasks,
  creating,
  onCreatingChange,
  limitReached,
  onLimitReachedChange,
  onCreate,
  onUpdate,
  onSetStatus,
  onDelete,
}: {
  projects: Project[];
  tasks: TaskRow[];
  creating: boolean;
  onCreatingChange: (open: boolean) => void;
  /** True opens the upgrade dialog. */
  limitReached: boolean;
  onLimitReachedChange: (open: boolean) => void;
  onCreate: (draft: ProjectDraft) => Promise<void>;
  /** `changed` holds only the fields the person changed. */
  onUpdate: (project: Project, changed: Partial<ProjectDraft>) => Promise<void>;
  onSetStatus: (project: Project, status: ProjectView) => void;
  /** Resolves to false when the delete failed. */
  /** Rejects when the delete failed; the dialog stays open. */
  onDelete: (project: Project) => Promise<void>;
}) {
  const [view, setView] = useState<ProjectView>("active");
  const [editing, setEditing] = useState<Project | null>(null);
  // A project that someone else deleted cannot be edited, so its dialog closes.
  const editable = editing === null || projects.some((p) => p.id === editing.id);
  const [editOpen, setEditOpen] = useState(false);
  const [deleting, setDeleting] = useState<Project | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const tasksOf = (id: string) => tasks.filter((t) => t.projectId === id);
  const deletingTasks = deleting ? tasksOf(deleting.id).length : 0;

  return (
    <div className="mx-auto max-w-[1080px]">
      <Tabs value={view} onValueChange={(value) => setView(value as ProjectView)}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <TabsList aria-label="Project lists">
            {VIEWS.map((v) => (
              <TabsTrigger key={v.value} value={v.value} className="px-3">
                {v.label}
                <span className="font-mono text-[11px] tabular-nums text-muted-foreground">
                  {formatCount(projects.filter((p) => projectView(p) === v.value).length)}
                </span>
              </TabsTrigger>
            ))}
          </TabsList>
          <Button onClick={() => onCreatingChange(true)}>
            <Plus data-icon="inline-start" />
            New project
          </Button>
        </div>

        {VIEWS.map((v) => {
          const rows = projectsIn(projects, v.value);
          return (
            <TabsContent key={v.value} value={v.value} className="mt-5">
              {rows.length === 0 ? (
                <EmptyState
                  className="border border-dashed"
                  icon={v.value === "active" ? <FolderPlus /> : <FolderArchive />}
                  title={v.value === "active" ? "No active projects" : "No archived projects"}
                  description={
                    v.value === "active"
                      ? "Create a project to start adding tasks."
                      : "An archived project shows here. Restore it to add tasks again."
                  }
                  action={
                    v.value === "active" ? (
                      <Button variant="outline" onClick={() => onCreatingChange(true)}>
                        <Plus data-icon="inline-start" />
                        New project
                      </Button>
                    ) : undefined
                  }
                />
              ) : (
                <Card className="gap-0 py-0">
                  <div
                    aria-hidden="true"
                    className={cn(
                      "hidden items-center gap-6 border-b bg-muted/40 px-4 py-2 text-xs font-medium text-muted-foreground md:grid",
                      PROJECT_GRID,
                    )}
                  >
                    <span>Name</span>
                    <span>Progress</span>
                    <span>Team</span>
                    <span className="text-right">Open</span>
                    <span />
                  </div>
                  <ul className="divide-y" aria-label={`${v.label} projects`}>
                    {rows.map((p) => (
                      <ProjectRow
                        key={p.id}
                        project={p}
                        tasks={tasksOf(p.id)}
                        onEdit={() => {
                          setEditing(p);
                          setEditOpen(true);
                        }}
                        onToggleArchive={() => onSetStatus(p, projectView(p) === "archived" ? "active" : "archived")}
                        onDelete={() => {
                          setDeleting(p);
                          setDeleteOpen(true);
                        }}
                      />
                    ))}
                  </ul>
                </Card>
              )}
            </TabsContent>
          );
        })}
      </Tabs>

      <ProjectDialog open={creating} onOpenChange={onCreatingChange} onSave={onCreate} />
      <ProjectDialog
        open={editable && editOpen}
        project={editing}
        onOpenChange={setEditOpen}
        onSave={(_draft, changed) => (editing ? onUpdate(editing, changed) : Promise.resolve())}
      />
      <ConfirmDialog
        open={deleteOpen}
        onOpenChange={setDeleteOpen}
        title={`Delete ${deleting?.name ?? "this project"}?`}
        description={
          deletingTasks > 0
            ? `This deletes the project and its ${plural(deletingTasks, "task")}. You cannot undo this.`
            : "This deletes the project. You cannot undo this."
        }
        confirmLabel="Delete project"
        pendingLabel="Deleting…"
        onConfirm={() => (deleting ? onDelete(deleting) : Promise.resolve())}
      />
      <UpgradeDialog open={limitReached} onOpenChange={onLimitReachedChange} />
    </div>
  );
}
