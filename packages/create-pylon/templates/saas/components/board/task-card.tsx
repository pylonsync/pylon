"use client";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { EmptyAvatar, PersonAvatar } from "@/components/person-avatar";
import { DueLabel, PriorityIcon, StatusIcon } from "@/components/task-ui";
import { cn } from "@/lib/utils";
import { STATUS_LABEL, TASK_STATUSES, type TaskRow } from "@/lib/tasks";

/**
 * One task on the board. The status glyph opens a menu that moves the task
 * to another column; the rest of the card opens the edit dialog.
 */
export function TaskCard({
  task,
  today,
  onOpen,
  onStatus,
}: {
  task: TaskRow;
  today: string;
  onOpen: () => void;
  onStatus: (status: string) => void;
}) {
  const done = task.status === "done";
  return (
    <div className="group relative rounded-lg bg-card p-3 shadow-xs ring-1 ring-foreground/8 transition-shadow hover:shadow-sm hover:ring-foreground/12">
      <div className="flex items-start gap-1.5">
        <DropdownMenu>
          <DropdownMenuTrigger
            render={
              <Button
                variant="ghost"
                size="icon-xs"
                className="relative z-10 -mt-0.5 -ml-1"
                aria-label={`Status of ${task.title}: ${STATUS_LABEL[task.status as keyof typeof STATUS_LABEL] ?? task.status}`}
              />
            }
          >
            <StatusIcon status={task.status} />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start" className="w-40">
            <DropdownMenuGroup>
              <DropdownMenuLabel>Status</DropdownMenuLabel>
              <DropdownMenuRadioGroup value={task.status} onValueChange={(value) => onStatus(String(value))}>
                {TASK_STATUSES.map((s) => (
                  <DropdownMenuRadioItem key={s} value={s} closeOnSelect>
                    <StatusIcon status={s} />
                    {STATUS_LABEL[s]}
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
        <Button
          variant="ghost"
          onClick={onOpen}
          className={cn(
            "h-auto min-w-0 flex-1 justify-start rounded-none p-0 text-left text-[13px] leading-snug font-normal whitespace-normal [overflow-wrap:anywhere] hover:bg-transparent aria-expanded:bg-transparent",
            "after:absolute after:inset-0 after:rounded-lg after:content-[''] focus-visible:ring-0 focus-visible:after:ring-3 focus-visible:after:ring-ring/50",
            done ? "text-muted-foreground" : "text-foreground",
          )}
        >
          {task.title}
        </Button>
      </div>
      <div className="mt-2.5 flex items-center gap-2 pl-6">
        <PriorityIcon priority={task.priority} />
        <DueLabel due={task.dueDate} today={today} done={done} />
        <span className="ml-auto">
          {task.assigneeId ? <PersonAvatar name={task.assigneeName || "Member"} size="xs" label /> : <EmptyAvatar />}
        </span>
      </div>
    </div>
  );
}
