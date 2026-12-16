import type { ReactNode } from "react";
import { CalendarDays, Mail, PhoneCall, StickyNote } from "lucide-react";
import { PersonAvatar } from "@/components/person-avatar";
import { ActivityComposer } from "@/components/activity-composer";
import { relativeTime, type ActivityKind } from "@/lib/pipeline";

export interface ActivityRow {
  id: string;
  kind: string;
  body: string;
  ownerId?: string | null;
  createdAt?: string | null;
}

const ICON: Record<string, ReactNode> = {
  note: <StickyNote />,
  call: <PhoneCall />,
  email: <Mail />,
  meeting: <CalendarDays />,
};

const VERB: Record<string, string> = {
  note: "added a note",
  call: "logged a call",
  email: "logged an email",
  meeting: "logged a meeting",
};

/** What happened on this deal, newest first, with the composer on top. */
export function ActivityTimeline({
  activities,
  ownerName,
  onLog,
}: {
  activities: ActivityRow[];
  ownerName: (id: string | null | undefined) => string | null;
  onLog: (kind: ActivityKind, body: string) => void | Promise<void>;
}) {
  const ordered = [...activities].sort((a, b) =>
    (b.createdAt ?? "").localeCompare(a.createdAt ?? ""),
  );

  return (
    <div className="space-y-4">
      <ActivityComposer onLog={onLog} />
      {ordered.length === 0 ? (
        <p className="px-1 py-6 text-center text-xs text-muted-foreground">
          No activity yet. Log the first call or note above.
        </p>
      ) : (
        <ol className="space-y-4">
          {ordered.map((activity) => (
            <li key={activity.id} className="flex gap-2.5">
              <div className="mt-0.5 flex size-6 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground [&_svg]:size-3">
                {ICON[activity.kind] ?? ICON.note}
              </div>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
                  <PersonAvatar name={ownerName(activity.ownerId) ?? "?"} size="sm" />
                  <span className="truncate font-medium text-foreground">
                    {ownerName(activity.ownerId) ?? "Someone"}
                  </span>
                  <span className="shrink-0">{VERB[activity.kind] ?? "added a note"}</span>
                  <span aria-hidden="true">·</span>
                  <time dateTime={activity.createdAt ?? undefined}>
                    {relativeTime(activity.createdAt)}
                  </time>
                </div>
                <p className="mt-1 whitespace-pre-wrap text-sm leading-relaxed">{activity.body}</p>
              </div>
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
