import { Link } from "@pylonsync/react";
import { EmptyAvatar, PersonAvatar } from "@/components/person-avatar";
import { DueLabel, PriorityIcon, ProjectMark, StatusIcon } from "@/components/task-ui";
import type { TaskRow } from "@/lib/tasks";

/** One open task in "Up next": a link to its project's board. */
export function TaskLine({ task, projectName, today }: { task: TaskRow; projectName?: string; today: string }) {
  return (
    <Link
      href={`/dashboard/projects/${task.projectId}`}
      className="flex items-center gap-3 px-4 py-2.5 transition-colors outline-none hover:bg-muted/60 focus-visible:bg-muted/60 active:bg-muted"
    >
      <PriorityIcon priority={task.priority} />
      <StatusIcon status={task.status} />
      <span title={task.title} className="line-clamp-2 min-w-0 flex-1 text-sm break-words sm:line-clamp-1">
        {task.title}
      </span>
      {projectName ? (
        <span className="hidden max-w-40 items-center gap-1.5 text-xs text-muted-foreground sm:inline-flex">
          <ProjectMark name={projectName} className="size-4 rounded-[4px] text-[7.5px]" />
          <span className="truncate" title={projectName}>
            {projectName}
          </span>
        </span>
      ) : null}
      <span className="min-w-16 shrink-0 text-right">
        <DueLabel due={task.dueDate} today={today} />
      </span>
      {task.assigneeId ? (
        <PersonAvatar name={task.assigneeName || "Member"} size="xs" label />
      ) : (
        <EmptyAvatar />
      )}
    </Link>
  );
}
