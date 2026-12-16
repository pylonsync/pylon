import { Link } from "@pylonsync/react";
import { Pin } from "lucide-react";
import { bodyPreview, type NoteRow as Note } from "@/lib/notes";
import { fullTime, relativeTime } from "@/lib/relative-time";

/** One note in the list: the title, the first line of the body and the edit time. A link to the note. */
export function NoteRow({ note, active, now }: { note: Note; active: boolean; now: Date }) {
  const title = note.title.trim();
  const line = bodyPreview(note.body);
  const edited = note.updatedAt ?? note.createdAt;
  return (
    <Link
      href={`/notes/${note.id}`}
      aria-current={active ? "page" : undefined}
      className="group/note flex min-w-0 flex-col gap-0.5 rounded-lg px-3 py-2 text-sm outline-none transition-colors hover:bg-sidebar-accent focus-visible:ring-[3px] focus-visible:ring-ring/50 aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-sidebar-accent-foreground"
    >
      <span className="flex min-w-0 items-center gap-1.5">
        {note.pinned ? <Pin aria-label="Pinned" className="size-3 shrink-0 text-muted-foreground" /> : null}
        <span className={title ? "truncate font-medium" : "truncate font-medium text-muted-foreground"}>
          {title || "Untitled"}
        </span>
      </span>
      <span className="flex min-w-0 items-baseline gap-2 text-xs text-muted-foreground">
        <time dateTime={edited ?? undefined} title={fullTime(edited)} className="shrink-0 tabular-nums">
          {relativeTime(edited, now)}
        </time>
        <span className="truncate">{line || "No text"}</span>
      </span>
    </Link>
  );
}
