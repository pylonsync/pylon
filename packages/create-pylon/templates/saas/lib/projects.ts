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
