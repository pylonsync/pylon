"use client";

import { useEffect, useRef, useState } from "react";
import { callFn } from "@pylonsync/react";
import { toast } from "@/components/ui/toast";
import type { ProjectDraft } from "@/components/projects/project-dialog";
import { ProjectsPage } from "@/components/projects/projects-page";
import { errorText, isLimitError } from "@/lib/errors";
import { reportFailure } from "@/lib/report-failure";
import type { Project, ProjectView } from "@/lib/projects";
import type { TaskRow } from "@/lib/tasks";
import { useLiveRows, usePreview } from "@/lib/use-live";

/**
 * The Projects page with live rows and the writes. Every write goes through
 * a server function: createProject and setProjectStatus enforce the free
 * plan's cap, and deleteProject also deletes the project's tasks. A
 * LIMIT_REACHED answer opens the upgrade dialog. Inside <StaticRows> the
 * writes change a local copy instead.
 */
export function ProjectsView({
  tenantId,
  projects: initialProjects,
  tasks: initialTasks,
}: {
  tenantId: string;
  projects: Project[];
  tasks: TaskRow[];
}) {
  const preview = usePreview();
  const liveProjects = useLiveRows<Project>("Project", initialProjects, tenantId);
  const tasks = useLiveRows<TaskRow>("Task", initialTasks, tenantId);
  const nextPreviewId = useRef(0);
  const [previewProjects, setPreviewProjects] = useState<Project[]>(initialProjects);
  useEffect(() => setPreviewProjects(initialProjects), [initialProjects]);
  const projects = preview ? previewProjects : liveProjects;
  const [creating, setCreating] = useState(false);
  const [limitReached, setLimitReached] = useState(false);

  // `/dashboard/projects?new=1` (from the Overview's empty state) opens the
  // create dialog.
  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    if (params.get("new") === "1") {
      setCreating(true);
      window.history.replaceState(null, "", window.location.pathname);
    }
  }, []);

  /**
   * Runs a write and resolves to true when it is done. A LIMIT_REACHED answer
   * opens the upgrade dialog and resolves to false; another error throws.
   */
  async function capped(write: () => Promise<unknown>): Promise<boolean> {
    try {
      await write();
      return true;
    } catch (err) {
      if (isLimitError(err)) {
        setLimitReached(true);
        return false;
      }
      throw new Error(errorText(err));
    }
  }

  async function create(draft: ProjectDraft) {
    if (preview) {
      setPreviewProjects((prev) => [
        {
          id: `preview-project-${++nextPreviewId.current}`,
          orgId: tenantId,
          name: draft.name,
          description: draft.description || null,
          status: "active",
          createdAt: new Date().toISOString(),
        },
        ...prev,
      ]);
      return;
    }
    const done = await capped(() =>
      callFn("createProject", {
        orgId: tenantId,
        name: draft.name,
        ...(draft.description ? { description: draft.description } : {}),
      }),
    );
    if (done) toast(`${draft.name} created`);
  }

  async function update(project: Project, changed: Partial<ProjectDraft>) {
    if (preview) {
      setPreviewProjects((prev) =>
        prev.map((row) =>
          row.id === project.id
            ? {
                ...row,
                ...(changed.name !== undefined ? { name: changed.name } : {}),
                ...(changed.description !== undefined ? { description: changed.description || null } : {}),
              }
            : row,
        ),
      );
      return;
    }
    if (Object.keys(changed).length === 0) return;
    // Only the changed fields. An empty description clears it.
    await capped(() => callFn("updateProject", { projectId: project.id, ...changed }));
  }

  async function setStatus(project: Project, status: ProjectView) {
    if (preview) {
      setPreviewProjects((prev) => prev.map((row) => (row.id === project.id ? { ...row, status } : row)));
      return;
    }
    const done = await reportFailure("The project did not change", () =>
      capped(() => callFn("setProjectStatus", { projectId: project.id, status })),
    );
    if (done) toast(status === "archived" ? `${project.name} archived` : `${project.name} restored`);
  }

  async function remove(project: Project) {
    if (preview) {
      setPreviewProjects((prev) => prev.filter((row) => row.id !== project.id));
      return;
    }
    await reportFailure("The project was not deleted", () => callFn("deleteProject", { projectId: project.id }));
    toast(`${project.name} deleted`);
  }

  return (
    <ProjectsPage
      projects={projects}
      tasks={tasks}
      creating={creating}
      onCreatingChange={setCreating}
      limitReached={limitReached}
      onLimitReachedChange={setLimitReached}
      onCreate={create}
      onUpdate={update}
      onSetStatus={(p, s) => void setStatus(p, s).catch(() => {})}
      onDelete={remove}
    />
  );
}
