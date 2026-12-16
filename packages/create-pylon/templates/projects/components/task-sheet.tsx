"use client";

import { Field, FieldLabel } from "@/components/ui/field";
import { Separator } from "@/components/ui/separator";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { LogTimeForm } from "@/components/log-time-form";
import { OptionSelect, type Option } from "@/components/option-select";
import { TimeEntries } from "@/components/time-entries";
import { TASK_STATUSES, duration, type Task, type TimeEntry } from "@/lib/work";

const STATUS_OPTIONS = TASK_STATUSES.map((status) => ({ value: status.id, label: status.label }));

/**
 * One task beside its board: its status and assignee, a form to log time,
 * and the time logged so far. The status select is how a task changes column
 * on a touch screen, where cards cannot be dragged.
 */
export function TaskSheet({
  task,
  entries,
  members,
  memberName,
  onOpenChange,
  onStatusChange,
  onAssigneeChange,
  onLog,
}: {
  /** The open task, or null when the sheet is closed. */
  task: Task | null;
  /** The time entries of this task. */
  entries: TimeEntry[];
  members: Option[];
  memberName: (id: string | null | undefined) => string | null;
  onOpenChange: (open: boolean) => void;
  onStatusChange: (status: string) => void;
  onAssigneeChange: (assigneeId: string | null) => void;
  onLog: (minutes: number, note: string) => void | Promise<void>;
}) {
  const logged = entries.reduce((sum, entry) => sum + (Number(entry.minutes) || 0), 0);
  const estimate = Number(task?.estimateMinutes) || 0;

  return (
    <Sheet open={task !== null} onOpenChange={onOpenChange}>
      <SheetContent side="right" className="w-full gap-0 sm:max-w-md">
        {task ? (
          <>
            <SheetHeader className="border-b pr-12">
              <SheetTitle className="min-w-0 text-base leading-snug [overflow-wrap:anywhere]">
                {task.title}
              </SheetTitle>
              <SheetDescription className="tabular">
                {duration(logged)} logged
                {estimate > 0 ? ` of ${duration(estimate)} estimated` : ""}
              </SheetDescription>
            </SheetHeader>
            <div className="flex min-h-0 flex-1 flex-col gap-6 overflow-y-auto p-4">
              <div className="grid grid-cols-2 gap-3">
                <Field>
                  <FieldLabel htmlFor="sheet-status">Status</FieldLabel>
                  <OptionSelect
                    id="sheet-status"
                    value={task.status}
                    options={STATUS_OPTIONS}
                    onValueChange={(next) => next && next !== task.status && onStatusChange(next)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="sheet-assignee">Assignee</FieldLabel>
                  <OptionSelect
                    id="sheet-assignee"
                    value={task.assigneeId ?? ""}
                    placeholder="Nobody"
                    clearLabel="Clear assignee"
                    options={members}
                    onValueChange={(next) => onAssigneeChange(next || null)}
                  />
                </Field>
              </div>
              <Separator />
              <section aria-labelledby="log-time-heading" className="flex flex-col gap-3">
                <h3 id="log-time-heading" className="text-sm font-semibold">
                  Log time
                </h3>
                {/* A new task gets a new form, so a half-typed entry stays with its task. */}
                <LogTimeForm key={task.id} onLog={onLog} />
              </section>
              <section aria-labelledby="time-logged-heading" className="flex flex-col gap-3">
                <h3 id="time-logged-heading" className="text-sm font-semibold">
                  Time logged
                  <span className="tabular ml-1.5 font-normal text-muted-foreground">{entries.length}</span>
                </h3>
                <TimeEntries entries={entries} memberName={memberName} />
                <p className="text-xs text-muted-foreground">
                  Nobody can edit or delete an entry. To correct one, log a negative entry.
                </p>
              </section>
            </div>
          </>
        ) : null}
      </SheetContent>
    </Sheet>
  );
}
