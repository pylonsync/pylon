// Pure project helpers. The decision logic stays
// out of the handler and in a pure function here, so it's exhaustively testable
// without a running server (see tests/projects.test.ts). functions/updateProject.ts
// is a thin wrapper around this.

/**
 * Trim + validate a project name. Returns the cleaned name, or null when it's
 * empty (or whitespace-only) or longer than 80 characters after trimming.
 */
export function normalizeProjectName(raw: string): string | null {
  const name = raw.trim();
  if (name.length < 1 || name.length > 80) return null;
  return name;
}

/** Longest project description. The project dialog sets the same maxLength. */
export const MAX_DESCRIPTION = 500;

/**
 * Trimmed description, "" when it is empty, or null when it is longer than
 * MAX_DESCRIPTION characters.
 */
export function normalizeProjectDescription(raw: string | null | undefined): string | null {
  const description = (raw ?? "").trim();
  return description.length > MAX_DESCRIPTION ? null : description;
}

/**
 * The description to store on an update: like normalizeProjectDescription,
 * but an unchanged description passes even when it is over the limit, so a
 * project saved before the limit existed can still be renamed.
 */
export function projectDescriptionForUpdate(
  raw: string | null | undefined,
  current: string | null | undefined,
): string | null {
  const description = (raw ?? "").trim();
  if (description === (current ?? "").trim()) return description;
  return normalizeProjectDescription(description);
}

/** A `Project` row. */
export interface Project {
  id: string;
  orgId: string;
  name: string;
  description?: string | null;
  status?: string;
  createdAt: string;
}

/** The two lists on the Projects page. */
export type ProjectView = "active" | "archived";

/** The list a project shows in. A row with no status is active. */
export function projectView(p: Pick<Project, "status">): ProjectView {
  return p.status === "archived" ? "archived" : "active";
}

/** Projects in one list, newest first. */
export function projectsIn(projects: Project[], view: ProjectView): Project[] {
  return projects
    .filter((p) => projectView(p) === view)
    .sort((a, b) => (a.createdAt < b.createdAt ? 1 : -1));
}

/**
 * Distinct assignees of a project's tasks, most tasks first, at most four.
 * `tasks` is one project's tasks.
 */
export function projectTeam(
  tasks: { assigneeId?: string | null; assigneeName?: string | null }[],
): { id: string; name: string }[] {
  const counts = new Map<string, { id: string; name: string; n: number }>();
  for (const t of tasks) {
    if (!t.assigneeId) continue;
    const cur = counts.get(t.assigneeId) ?? { id: t.assigneeId, name: t.assigneeName || "Member", n: 0 };
    cur.n++;
    counts.set(t.assigneeId, cur);
  }
  return [...counts.values()].sort((a, b) => b.n - a.n).slice(0, 4).map(({ id, name }) => ({ id, name }));
}
