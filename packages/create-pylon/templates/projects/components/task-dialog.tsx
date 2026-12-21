"use client";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { TaskForm, type TaskDraft } from "@/components/task-form";
import type { Option } from "@/components/option-select";

export type { TaskDraft };

/** A new task, in a dialog. Each open starts with empty fields. */
export function TaskDialog({
  open,
  projectName,
  members,
  onOpenChange,
  onCreate,
}: {
  open: boolean;
  projectName: string;
  members: Option[];
  onOpenChange: (open: boolean) => void;
  onCreate: (draft: TaskDraft) => void | Promise<void>;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>New task</DialogTitle>
          <DialogDescription className="[overflow-wrap:anywhere]">
            The task goes on the {projectName} board.
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <TaskForm
            members={members}
            onCancel={() => onOpenChange(false)}
            onSubmit={async (draft) => {
              await onCreate(draft);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
