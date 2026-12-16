import type { ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { Meter } from "@/components/meter";
import { DueDate } from "@/components/due-date";
import { calendarDay } from "@/lib/format";
import {
  PROJECT_STATUSES,
  budgetState,
  duration,
  progress,
  type Project,
  type Task,
} from "@/lib/work";

/**
 * The project list: client, task progress, budget used and due date.
 * `actions` renders the menu at the end of a row.
 */
export function ProjectsTable({
  projects,
  tasks,
  loggedMinutes,
  clientName,
  showStatus,
  loading,
  empty,
  onOpen,
  actions,
}: {
  projects: Project[];
  tasks: Task[];
  /** Minutes logged per project id. */
  loggedMinutes: Map<string, number>;
  clientName: (id: string | null | undefined) => string | null;
  /** Show a status badge beside the name, for a list with mixed statuses. */
  showStatus?: boolean;
  loading?: boolean;
  empty: ReactNode;
  onOpen: (project: Project) => void;
  actions: (project: Project) => ReactNode;
}) {
  const tasksByProject = new Map<string, Task[]>();
  for (const task of tasks) {
    const list = tasksByProject.get(task.projectId) ?? [];
    list.push(task);
    tasksByProject.set(task.projectId, list);
  }

  const columns: ColumnDef<Project>[] = [
    {
      key: "name",
      header: "Project",
      className: "w-[52%] md:w-[28%]",
      cell: (row) => (
        <span className="min-w-0">
          <span className="flex min-w-0 items-center gap-2">
            <span className="truncate font-medium">{row.name}</span>
            {showStatus && row.status !== "active" ? (
              <Badge variant="outline">
                {PROJECT_STATUSES.find((s) => s.id === row.status)?.label ?? row.status}
              </Badge>
            ) : null}
          </span>
          <span className="block truncate text-xs text-muted-foreground md:hidden">
            {clientName(row.clientId) ?? "No client"}
          </span>
        </span>
      ),
    },
    {
      key: "client",
      header: "Client",
      hideBelow: "md",
      cell: (row) => <span className="text-muted-foreground">{clientName(row.clientId) ?? "—"}</span>,
    },
    {
      key: "progress",
      header: "Progress",
      className: "w-[34%] md:w-48",
      cell: (row) => {
        const p = progress(tasksByProject.get(row.id) ?? []);
        return (
          <Meter
            ratio={p.ratio ?? 0}
            tone="primary"
            label={`${p.done}/${p.total}`}
            title={`${p.done} of ${p.total} tasks done`}
          />
        );
      },
    },
    {
      key: "time",
      header: "Budget used",
      hideBelow: "lg",
      className: "w-56",
      cell: (row) => {
        const minutes = loggedMinutes.get(row.id) ?? 0;
        const state = budgetState(row.budgetMinutes, minutes);
        const budget = Number(row.budgetMinutes) || 0;
        return state === "none" ? (
          <span className="text-muted-foreground">{duration(minutes)} logged</span>
        ) : (
          <Meter
            ratio={minutes / budget}
            tone={state === "over" ? "danger" : state === "near" ? "warn" : "neutral"}
            label={`${duration(minutes)} / ${duration(budget)}`}
            title={
              state === "over"
                ? `Over budget by ${duration(minutes - budget)}`
                : `${duration(budget - minutes)} left`
            }
          />
        );
      },
    },
    {
      key: "due",
      header: "Due",
      hideBelow: "sm",
      className: "w-24",
      cell: (row) => (
        <span className="tabular text-muted-foreground">
          {calendarDay(row.dueDate) ? <DueDate value={row.dueDate} /> : "—"}
        </span>
      ),
    },
    {
      key: "actions",
      header: "",
      className: "w-14 text-right",
      // DataTable does not open the row for a click on this menu.
      cell: (row) => actions(row),
    },
  ];

  return (
    <DataTable
      rows={projects}
      columns={columns}
      loading={loading}
      label="Projects"
      onRowClick={onOpen}
      empty={empty}
    />
  );
}
