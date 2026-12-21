import { PersonAvatar } from "@/components/person-avatar";
import { relativeTime } from "@/lib/format";
import type { ActivityRow } from "@/lib/requests";

const VERB: Record<string, string> = {
  created: "filed the request",
  edited: "changed the request",
  approved: "approved the request",
  rejected: "rejected the request",
  commented: "commented",
};

/** What happened on a request, oldest first. */
export function ActivityTimeline({ activities }: { activities: ActivityRow[] }) {
  if (activities.length === 0) {
    return <p className="text-sm text-muted-foreground">Nothing yet.</p>;
  }
  return (
    <ol className="grid gap-4">
      {activities.map((activity) => (
        <li key={activity.id} className="flex min-w-0 gap-3">
          <PersonAvatar name={activity.actorName} size="sm" />
          <div className="min-w-0 flex-1">
            <p className="text-sm">
              <span className="font-medium">{activity.actorName}</span>{" "}
              <span className="text-muted-foreground">{VERB[activity.kind] ?? activity.kind}</span>
              <span className="text-muted-foreground"> · {relativeTime(activity.createdAt)}</span>
            </p>
            {activity.text ? (
              <p className="mt-1 text-sm whitespace-pre-wrap [overflow-wrap:anywhere]">{activity.text}</p>
            ) : null}
          </div>
        </li>
      ))}
    </ol>
  );
}
