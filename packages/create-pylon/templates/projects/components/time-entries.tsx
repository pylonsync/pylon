import { Clock } from "lucide-react";
import { PersonAvatar } from "@/components/person-avatar";
import { relativeTime } from "@/lib/format";
import { duration, type TimeEntry } from "@/lib/work";

/** The time logged on a task, newest first. */
export function TimeEntries({
  entries,
  memberName,
}: {
  entries: TimeEntry[];
  memberName: (id: string | null | undefined) => string | null;
}) {
  const newest = [...entries].sort((a, b) => (b.spentOn ?? "").localeCompare(a.spentOn ?? ""));
  if (newest.length === 0) {
    return (
      <p className="flex items-center gap-2 py-2 text-sm text-muted-foreground">
        <Clock className="size-4" />
        No time logged.
      </p>
    );
  }
  return (
    <ol aria-label="Time logged" className="divide-y rounded-lg border">
      {newest.map((entry) => {
        // The stored name covers a person who has left the team.
        const name = memberName(entry.userId) ?? entry.authorName ?? null;
        return (
          <li key={entry.id} className="flex items-center gap-3 px-3 py-2 text-sm">
            <span
              className={
                entry.minutes < 0 ? "tabular w-14 shrink-0 font-medium text-destructive" : "tabular w-14 shrink-0 font-medium"
              }
            >
              {entry.minutes < 0 ? "−" : ""}
              {duration(Math.abs(entry.minutes))}
            </span>
            <span className="min-w-0 flex-1">
              <span className="flex min-w-0 items-center gap-1.5 text-muted-foreground">
                {name ? <PersonAvatar name={name} size="sm" /> : null}
                <span className="truncate">{name ?? "Unknown"}</span>
              </span>
              {entry.note ? <span className="block truncate text-xs text-muted-foreground">{entry.note}</span> : null}
            </span>
            <time className="shrink-0 text-xs text-muted-foreground" dateTime={entry.spentOn ?? undefined}>
              {relativeTime(entry.spentOn)}
            </time>
          </li>
        );
      })}
    </ol>
  );
}
