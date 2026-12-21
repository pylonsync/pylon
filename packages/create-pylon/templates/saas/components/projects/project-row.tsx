"use client";

import { Link } from "@pylonsync/react";
import { Archive, ArchiveRestore, MoreHorizontal, Pencil, Trash2 } from "lucide-react";
import { AvatarGroup } from "@/components/ui/avatar";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { PersonAvatar } from "@/components/person-avatar";
import { ProjectMark, TaskProgress } from "@/components/task-ui";
import { formatCount } from "@/lib/format";
import { projectTeam, projectView, type Project } from "@/lib/projects";
import { progressOf, type TaskRow } from "@/lib/tasks";

/** The grid both the column headings and each row use, from `md` up. */
export const PROJECT_GRID = "md:grid-cols-[minmax(0,1fr)_200px_96px_64px_32px]";

/** One project: its name, progress, the people on it, open tasks, and actions. */
export function ProjectRow({
  project,
  tasks,
  onEdit,
  onToggleArchive,
  onDelete,
}: {
  project: Project;
  /** The project's own tasks. */
  tasks: TaskRow[];
  onEdit: () => void;
  onToggleArchive: () => void;
  onDelete: () => void;
}) {
  const pr = progressOf(tasks);
  const archived = projectView(project) === "archived";
  const team = projectTeam(tasks);
  return (
    <li
      className={`grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 gap-y-2 px-4 py-3 transition-colors hover:bg-muted/40 md:gap-6 ${PROJECT_GRID}`}
    >
      <Link href={`/dashboard/projects/${project.id}`} className="flex min-w-0 items-center gap-3 rounded-md outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
        <ProjectMark name={project.name} className="size-8" />
        <span className="min-w-0">
          <span title={project.name} className="block truncate text-sm font-medium">
            {project.name}
          </span>
          <span title={project.description || undefined} className="block truncate text-[13px] text-muted-foreground">
            {project.description || "No description"}
          </span>
        </span>
      </Link>
      <TaskProgress percent={pr.percent} className="col-span-2 row-start-2 md:col-span-1 md:row-start-auto" />
      <AvatarGroup className="hidden -space-x-1 md:flex">
        {team.map((m) => (
          <PersonAvatar key={m.id} name={m.name} size="xs" label />
        ))}
      </AvatarGroup>
      <span className="hidden text-right font-mono text-[13px] tabular-nums text-muted-foreground md:block">
        {formatCount(pr.total - pr.done)}
      </span>
      <div className="col-start-2 row-start-1 flex justify-end md:col-start-auto md:row-start-auto">
        <DropdownMenu>
          <DropdownMenuTrigger
            render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${project.name}`} />}
          >
            <MoreHorizontal />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-44">
            <DropdownMenuItem onSelect={onEdit}>
              <Pencil />
              Edit
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={onToggleArchive}>
              {archived ? <ArchiveRestore /> : <Archive />}
              {archived ? "Restore" : "Archive"}
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={onDelete}>
              <Trash2 />
              Delete
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
    </li>
  );
}
