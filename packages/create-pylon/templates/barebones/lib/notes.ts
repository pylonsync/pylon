/** A Note row, as the live query returns it. */
export interface NoteRow {
  id: string;
  userId?: string;
  title: string;
  body: string;
  pinned: boolean;
  createdAt?: string | null;
  updatedAt?: string | null;
}

/** The fields the editor writes. */
export type NoteText = Pick<NoteRow, "title" | "body">;

/** The note's last edit time in milliseconds, or 0 when it has none. */
export function editedAt(note: NoteRow): number {
  const time = Date.parse(note.updatedAt ?? note.createdAt ?? "");
  return Number.isNaN(time) ? 0 : time;
}

/** Newest edit first. Notes with the same time keep a stable order by id. */
export function sortNotes(notes: NoteRow[]): NoteRow[] {
  return [...notes].sort((a, b) => editedAt(b) - editedAt(a) || a.id.localeCompare(b.id));
}

/** True when the title or the body contains `query`, case-insensitive. An empty query matches every note. */
export function matchesQuery(note: NoteRow, query: string): boolean {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) return true;
  return (
    (note.title ?? "").toLocaleLowerCase().includes(needle) ||
    (note.body ?? "").toLocaleLowerCase().includes(needle)
  );
}

/** The notes that match `query`, split into pinned and the rest, each sorted newest first. */
export function groupNotes(notes: NoteRow[], query: string): { pinned: NoteRow[]; others: NoteRow[] } {
  const shown = sortNotes(notes.filter((note) => matchesQuery(note, query)));
  return {
    pinned: shown.filter((note) => note.pinned),
    others: shown.filter((note) => !note.pinned),
  };
}

/** The first line of the body that has text, with runs of space made one space. */
export function bodyPreview(body: string): string {
  const line = (body ?? "").split("\n").find((l) => l.trim() !== "") ?? "";
  return line.replace(/\s+/g, " ").trim().slice(0, 200);
}

/** The title of a copy. The server function uses it too. */
export function copyTitle(title: string): string {
  const trimmed = (title ?? "").trim();
  return trimmed ? `${trimmed} copy` : "Untitled copy";
}
