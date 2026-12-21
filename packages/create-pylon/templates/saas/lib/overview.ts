import { projectView, type Project } from "./projects";
import { compareTasks, daysUntil, type TaskRow } from "./tasks";

/** Rows the Overview's "Up next" list shows. */
export const UP_NEXT_LIMIT = 8;
/** Rows the "Recently completed" list shows. */
export const RECENT_LIMIT = 4;

export interface OverviewData {
  /** Projects that are not archived. */
  active: Project[];
  /** Tasks in active projects. */
  tasks: TaskRow[];
  openCount: number;
  doneCount: number;
  dueThisWeek: number;
  overdue: number;
  doneThisWeek: number;
  /** Open tasks by due date, earliest first, undated last. */
  upNext: { everyone: TaskRow[]; mine: TaskRow[] };
  /** Open tasks assigned to the person. */
  mineCount: number;
  /** The last tasks done, newest first. */
  recent: TaskRow[];
}

function byDueDate(a: TaskRow, b: TaskRow): number {
  const da = a.dueDate ?? "9999";
  const db = b.dueDate ?? "9999";
  if (da !== db) return da < db ? -1 : 1;
  return compareTasks(a, b);
}

/** The Overview's numbers and lists for one workspace on `today` (`YYYY-MM-DD`). */
export function overviewData(projects: Project[], allTasks: TaskRow[], userId: string, today: string): OverviewData {
  const active = projects.filter((p) => projectView(p) === "active");
  const activeIds = new Set(active.map((p) => p.id));
  const tasks = allTasks.filter((t) => activeIds.has(t.projectId));
  const open = tasks.filter((t) => t.status !== "done");
  const mine = open.filter((t) => t.assigneeId === userId);
  return {
    active,
    tasks,
    openCount: open.length,
    doneCount: tasks.length - open.length,
    dueThisWeek: open.filter((t) => {
      if (!t.dueDate) return false;
      const d = daysUntil(t.dueDate, today);
      return d >= 0 && d <= 7;
    }).length,
    overdue: open.filter((t) => t.dueDate && daysUntil(t.dueDate, today) < 0).length,
    doneThisWeek: tasks.filter(
      (t) => t.status === "done" && t.completedAt && daysUntil(t.completedAt.slice(0, 10), today) >= -7,
    ).length,
    upNext: {
      everyone: [...open].sort(byDueDate).slice(0, UP_NEXT_LIMIT),
      mine: [...mine].sort(byDueDate).slice(0, UP_NEXT_LIMIT),
    },
    mineCount: mine.length,
    recent: tasks
      .filter((t) => t.status === "done" && t.completedAt)
      .sort((a, b) => (a.completedAt! < b.completedAt! ? 1 : -1))
      .slice(0, RECENT_LIMIT),
  };
}
