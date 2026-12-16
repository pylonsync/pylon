"use client";

import { useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { LayoutGrid, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { EmptyState } from "@/components/empty-state";
import { ConfirmDialog } from "@/components/studio/confirm-dialog";
import { PageHeader } from "@/components/studio/page-header";
import { ProjectSheet, type ProjectDraft } from "@/components/studio/project-sheet";
import { ProjectTable } from "@/components/studio/project-table";
import type { ProjectRow } from "@/lib/agency";
import { featureMessage, orderedProjects, readWholeNumber } from "@/lib/studio";

/**
 * `/dashboard/work`: the portfolio. Projects are public-read, so this is a
 * live query: a change to `selected` shows in the homepage's Selected work on
 * its next render, and in every open dashboard at once. Writes go through the
 * owner-only functions.
 */
export function WorkPanel() {
  const { data: projects } = db.useQuery<ProjectRow>("Project");
  const [editing, setEditing] = useState<ProjectRow | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const [deleting, setDeleting] = useState<ProjectRow | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const featured = projects.filter((p) => p.selected && p.published).length;

  function open(project: ProjectRow | null) {
    setEditing(project);
    setSheetOpen(true);
  }

  async function flag(project: ProjectRow, patch: { selected?: boolean; published?: boolean }) {
    setBusyId(project.id);
    try {
      await reportFailure("The project did not change", async () => {
        await callFn("setProjectFlags", { id: project.id, ...patch });
        if (patch.selected !== undefined) toast(featureMessage(project, patch.selected));
        else toast(patch.published ? `${project.title} is published` : `${project.title} is a draft`);
      });
    } finally {
      setBusyId(null);
    }
  }

  function save(draft: ProjectDraft, changes: Partial<ProjectDraft>) {
    // A new project sends every field. An edit sends only the changed fields,
    // so it does not undo a change that another tab made.
    const fields = editing ? changes : draft;
    const text = (value: string | undefined) => (value === undefined ? undefined : value.trim());
    return reportFailure("The project did not save", async () => {
      await callFn("upsertProject", {
        id: editing?.id,
        title: text(fields.title),
        client: text(fields.client),
        summary: text(fields.summary),
        year: text(fields.year),
        tags: text(fields.tags),
        selected: fields.selected,
        published: fields.published,
        order: fields.order === undefined ? undefined : (readWholeNumber(fields.order) ?? 0),
        challenge: text(fields.challenge),
        approach: text(fields.approach),
        outcome: text(fields.outcome),
        liveUrl: text(fields.liveUrl),
      });
      toast(editing ? "Project saved" : "Project added");
    });
  }

  function remove(project: ProjectRow) {
    return reportFailure("The project was not deleted", async () => {
      await callFn("deleteProject", { id: project.id });
      toast(`${project.title} is deleted`);
    });
  }

  return (
    <>
      <PageHeader
        title="Work"
        description={`The portfolio. ${featured} ${featured === 1 ? "project shows" : "projects show"} in Selected work on the homepage.`}
      >
        <Button onClick={() => open(null)}>
          <Plus />
          New project
        </Button>
      </PageHeader>
      <div className="p-4 md:p-8">
        <ProjectTable
          projects={orderedProjects(projects)}
          busyId={busyId}
          handlers={{ onEdit: open, onDelete: setDeleting, onFlag: (p, patch) => void flag(p, patch).catch(() => {}) }}
          empty={
            <EmptyState
              icon={<LayoutGrid />}
              title="No projects yet"
              description="Add a case study. It shows on the site when you publish it."
              action={<Button onClick={() => open(null)}>New project</Button>}
            />
          }
        />
      </div>
      <ProjectSheet
        open={sheetOpen}
        project={editing}
        nextOrder={projects.length}
        onOpenChange={setSheetOpen}
        onSave={save}
      />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(next) => (next ? null : setDeleting(null))}
        title={`Delete ${deleting?.title ?? "this project"}?`}
        description="The case study goes away from the site. Invoices for the project keep its title. You cannot undo this."
        onConfirm={async () => {
          if (deleting) await remove(deleting);
        }}
      />
    </>
  );
}
