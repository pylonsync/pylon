import { Card, CardHeader, CardTitle } from "@/components/ui/card";
import { PersonAvatar } from "@/components/person-avatar";
import { StatusIcon } from "@/components/task-ui";
import { shortDay } from "@/lib/format";
import type { TaskRow } from "@/lib/tasks";

/** The last tasks done, newest first. */
export function RecentlyDone({ tasks, today }: { tasks: TaskRow[]; today: string }) {
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b py-2.5">
        <CardTitle className="text-sm font-semibold">Recently completed</CardTitle>
      </CardHeader>
      <ul className="divide-y">
        {tasks.map((t) => (
          <li key={t.id} className="flex items-center gap-2.5 px-4 py-2.5">
            <StatusIcon status="done" />
            <span title={t.title} className="min-w-0 flex-1 truncate text-[13px] text-muted-foreground">
              {t.title}
            </span>
            {t.assigneeId ? <PersonAvatar name={t.assigneeName || "Member"} size="xs" label /> : null}
            <span className="min-w-12 shrink-0 whitespace-nowrap text-right text-xs tabular-nums text-muted-foreground">
              {t.completedAt ? shortDay(t.completedAt.slice(0, 10), today) : null}
            </span>
          </li>
        ))}
      </ul>
    </Card>
  );
}
