"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ProjectForm, type ProjectDraft } from "@/components/project-form";
import type { Project } from "@/lib/work";

export type { ProjectDraft };

/**
 * A new project, or an edit of `project`, in a dialog. The form unmounts when
 * the dialog closes, so each open starts from the saved values.
 */
export function ProjectDialog({
  open,
  project,
  clients,
  defaultClientId,
  onOpenChange,
  onSave,
}: {
  open: boolean;
  /** The project to edit. Omit it for a new project. */
  project?: Project;
  clients: Array<{ id: string; name: string }>;
  defaultClientId?: string;
  onOpenChange: (open: boolean) => void;
  /** Every field for a new project; only the changed fields for an edit. */
  onSave: (draft: Partial<ProjectDraft>) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{project ? "Edit project" : "New project"}</DialogTitle>
          <DialogDescription>
            {project
              ? "Logged time does not change here."
              : "The project starts as active, with an empty task board."}
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <ProjectForm
            // A different project gets a fresh form, with its own values.
            key={project?.id ?? "new"}
            project={project}
            clients={clients}
            defaultClientId={defaultClientId}
            submitLabel={project ? "Save changes" : "Create project"}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onSave(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
