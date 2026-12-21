"use client";

import { useEffect, useState } from "react";
import { db, useRouter } from "@pylonsync/react";
import { FolderKanban, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { calendarDay } from "@/lib/format";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { FilterTabs } from "@/components/filter-tabs";
import { SummaryBar } from "@/components/summary-bar";
import { ProjectsTable } from "@/components/projects-table";
import { ProjectActions } from "@/components/project-actions";
import { ProjectDialog, type ProjectDraft } from "@/components/project-dialog";
import { RequireAuth } from "@/components/require-auth";
import {
  DEFAULT_PROJECT_TAB,
  PROJECT_STATUSES,
  PROJECT_TABS,
  inProjectTab,
  minutesForProject,
  portfolio,
  type Project,
} from "@/lib/work";
import { Workspace, type WorkspaceData } from "./workspace";

export function ProjectsView({ openNew }: { openNew?: boolean }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <Projects data={data} openNew={openNew} />}</Workspace>
    </RequireAuth>
  );
}

function Projects({ data, openNew }: { data: WorkspaceData; openNew?: boolean }) {
  const router = useRouter();
  // `undefined` is closed, `null` is a new project, an id is an edit.
  const [editing, setEditing] = useState<string | null | undefined>(openNew ? null : undefined);
  const editingProject = editing ? data.projects.find((p) => p.id === editing) : undefined;
  const [tab, setTab] = useState(DEFAULT_PROJECT_TAB);

  // ⌘K "New project" navigates here while the list may already be mounted.
  useEffect(() => {
    if (openNew) setEditing(null);
  }, [openNew]);

  const logged = new Map(
    data.projects.map((p) => [p.id, minutesForProject(p.id, data.entries)] as const),
  );
  // Soonest due first, then by name. A project without a date sorts last.
  const rows = data.projects
    .filter((project) => inProjectTab(tab, project))
    .sort(
      (a, b) =>
        (calendarDay(a.dueDate) || "9999").localeCompare(calendarDay(b.dueDate) || "9999") ||
        a.name.localeCompare(b.name),
    );

  async function save(draft: Partial<ProjectDraft>) {
    if (editing) {
      if (!editingProject) throw new Error("The project is no longer available.");
      // Only the changed fields. Nothing changed means nothing to write.
      if (Object.keys(draft).length === 0) return;
      await db.update("Project", editingProject.id, draft);
      toast("Project saved", { description: draft.name ?? editingProject.name });
    } else {
      const id = await db.insert("Project", { ...draft, status: "active" });
      toast("Project created", { description: draft.name });
      if (typeof id === "string") router.push(`/projects/${id}`);
    }
  }

  function setStatus(project: Project, status: string) {
    void reportFailure("The status was not changed", async () => {
      await db.update("Project", project.id, { status });
      const label = PROJECT_STATUSES.find((s) => s.id === status)?.label ?? status;
      toast(`Project set to ${label.toLowerCase()}`, { description: project.name });
    }).catch(() => {});
  }

  return (
    <>
      <PageHeader title="Projects" count={data.navCounts["/"]}>
        <Button size="sm" onClick={() => setEditing(null)}>
          <Plus />
          <span className="max-sm:sr-only">New project</span>
        </Button>
      </PageHeader>

      <SummaryBar portfolio={portfolio(data.projects, data.entries)} />

      <FilterTabs
        label="Project status"
        value={tab}
        onChange={setTab}
        tabs={PROJECT_TABS.map((t) => ({ id: t.id, label: t.label, count: data.projectCounts[t.id] }))}
      />

      <ProjectsTable
        projects={rows}
        tasks={data.tasks}
        loggedMinutes={logged}
        clientName={data.clientName}
        showStatus={tab === "all"}
        loading={data.loading}
        onOpen={(project) => router.push(`/projects/${project.id}`)}
        actions={(project) => (
          <ProjectActions
            name={project.name}
            status={project.status}
            onEdit={() => setEditing(project.id)}
            onStatusChange={(status) => setStatus(project, status)}
          />
        )}
        empty={
          <EmptyState
            icon={<FolderKanban />}
            title={data.projects.length === 0 ? "No projects" : "No projects with this status"}
            description={
              data.projects.length === 0
                ? "A project holds a task board and the time logged on it."
                : "Select a different tab to see the other projects."
            }
            action={
              data.projects.length === 0 ? (
                <Button size="sm" onClick={() => setEditing(null)}>
                  <Plus />
                  New project
                </Button>
              ) : undefined
            }
          />
        }
      />

      <ProjectDialog
        open={editing === null || editingProject !== undefined}
        project={editingProject}
        clients={data.clients}
        onOpenChange={(open) => {
          if (!open) setEditing(undefined);
        }}
        onSave={save}
      />
    </>
  );
}
