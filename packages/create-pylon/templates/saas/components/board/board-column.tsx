"use client";

import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { StatusIcon } from "@/components/task-ui";
import { formatCount } from "@/lib/format";
import { STATUS_LABEL, type TaskRow, type TaskStatus } from "@/lib/tasks";
import { TaskCard } from "./task-card";

/** Cards a column shows before its "Show all" button. */
export const COLUMN_LIMIT = 50;

/** One status column: its tasks in board order, and a button to add one. */
export function BoardColumn({
  status,
  tasks,
  expanded,
  today,
  onExpand,
  onAdd,
  onOpen,
  onStatus,
}: {
  status: TaskStatus;
  /** The column's tasks, sorted. */
  tasks: TaskRow[];
  expanded: boolean;
  today: string;
  onExpand: () => void;
  onAdd: () => void;
  onOpen: (task: TaskRow) => void;
  onStatus: (task: TaskRow, status: string) => void;
}) {
  const shown = expanded ? tasks : tasks.slice(0, COLUMN_LIMIT);
  return (
    <section aria-label={STATUS_LABEL[status]} className="flex flex-col rounded-xl bg-muted/60 p-1.5 md:min-h-80">
      <header className="flex items-center gap-2 px-2 pt-1 pb-2">
        <StatusIcon status={status} />
        <h2 className="text-[13px] font-medium">{STATUS_LABEL[status]}</h2>
        <span className="font-mono text-xs tabular-nums text-muted-foreground">{formatCount(tasks.length)}</span>
        <Button
          variant="ghost"
          size="icon-xs"
          className="ml-auto text-muted-foreground"
          aria-label={`Add a task to ${STATUS_LABEL[status]}`}
          onClick={onAdd}
        >
          <Plus />
        </Button>
      </header>
      <ul className="flex flex-col gap-1.5">
        {shown.map((t) => (
          <li key={t.id}>
            <TaskCard task={t} today={today} onOpen={() => onOpen(t)} onStatus={(s) => onStatus(t, s)} />
          </li>
        ))}
      </ul>
      {shown.length < tasks.length ? (
        <Button variant="ghost" size="sm" className="mt-1.5 text-muted-foreground" onClick={onExpand}>
          Show all {formatCount(tasks.length)}
        </Button>
      ) : null}
    </section>
  );
}
