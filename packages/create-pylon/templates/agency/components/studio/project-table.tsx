"use client";

import type { ReactNode } from "react";
import { ArrowUpRight, Eye, EyeOff, MoreHorizontal, Pencil, Star, Trash2 } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Toggle } from "@/components/ui/toggle";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { DataTable, type ColumnDef } from "@/components/data-table";
import type { ProjectRow } from "@/lib/agency";

export interface ProjectHandlers {
  onEdit: (project: ProjectRow) => void;
  onDelete: (project: ProjectRow) => void;
  onFlag: (project: ProjectRow, patch: { selected?: boolean; published?: boolean }) => void;
}

/**
 * The portfolio. The star puts a project in "Selected work" on the homepage;
 * the eye publishes it. A click on a row opens it for editing.
 */
export function ProjectTable({
  projects,
  busyId,
  empty,
  handlers,
}: {
  projects: ProjectRow[];
  busyId: string | null;
  empty: ReactNode;
  handlers: ProjectHandlers;
}) {
  const columns: ColumnDef<ProjectRow>[] = [
    {
      key: "title",
      header: "Project",
      className: "w-auto",
      cell: (project) => (
        <span className="flex min-w-0 flex-col">
          <span className="flex min-w-0 items-center gap-2">
            <span className="truncate font-medium">{project.title}</span>
            {!project.published ? <Badge variant="secondary">Draft</Badge> : null}
          </span>
          <span className="truncate text-xs text-muted-foreground">{project.client}</span>
        </span>
      ),
    },
    { key: "year", header: "Year", hideBelow: "md", className: "w-20", cell: (p) => p.year || "None" },
    {
      key: "flags",
      header: "Homepage",
      className: "w-28",
      cell: (project) => (
        <span className="flex items-center gap-0.5">
          <FlagToggle
            label={project.selected ? "Remove from the homepage" : "Feature on the homepage"}
            pressed={project.selected}
            disabled={busyId === project.id}
            onPressedChange={(selected) => handlers.onFlag(project, { selected })}
          >
            <Star className={project.selected ? "fill-current" : undefined} />
          </FlagToggle>
          <FlagToggle
            label={project.published ? "Unpublish" : "Publish"}
            pressed={project.published}
            disabled={busyId === project.id}
            onPressedChange={(published) => handlers.onFlag(project, { published })}
          >
            {project.published ? <Eye /> : <EyeOff />}
          </FlagToggle>
        </span>
      ),
    },
    {
      key: "actions",
      header: "",
      className: "w-16",
      cell: (project) => (
        <span>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${project.title}`} />}
            >
              <MoreHorizontal />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-48">
              <DropdownMenuItem onSelect={() => handlers.onEdit(project)}>
                <Pencil />
                Edit
              </DropdownMenuItem>
              <DropdownMenuItem render={<a href={`/work/${project.slug}`} target="_blank" rel="noreferrer" />}>
                <ArrowUpRight />
                Open the case study
              </DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => handlers.onDelete(project)}>
                <Trash2 />
                Delete
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </span>
      ),
    },
  ];

  return (
    <div className="overflow-hidden rounded-xl border">
      <DataTable label="Projects" rows={projects} columns={columns} onRowClick={handlers.onEdit} empty={empty} />
    </div>
  );
}

function FlagToggle({
  label,
  pressed,
  disabled,
  onPressedChange,
  children,
}: {
  label: string;
  pressed: boolean;
  disabled: boolean;
  onPressedChange: (pressed: boolean) => void;
  children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Toggle
            size="sm"
            aria-label={label}
            pressed={pressed}
            disabled={disabled}
            onPressedChange={onPressedChange}
            className="text-muted-foreground data-[pressed]:text-foreground aria-pressed:text-foreground"
          />
        }
      >
        {children}
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}
