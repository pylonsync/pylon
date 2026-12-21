import { Link } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardHeader, CardTitle } from "@/components/ui/card";
import { ProjectMark, TaskProgress } from "@/components/task-ui";
import type { Project } from "@/lib/projects";
import { progressOf, type TaskRow } from "@/lib/tasks";

/** Active projects with the share of their tasks that is done. */
export function ProjectProgressList({ projects, tasks }: { projects: Project[]; tasks: TaskRow[] }) {
  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b py-2.5">
        <CardTitle className="text-sm font-semibold">Projects</CardTitle>
        <CardAction>
          <Button variant="ghost" size="xs" render={<Link href="/dashboard/projects" />}>
            View all
          </Button>
        </CardAction>
      </CardHeader>
      {projects.length === 0 ? (
        <p className="px-4 py-10 text-center text-sm text-muted-foreground">No active projects.</p>
      ) : (
        <ul className="divide-y">
          {projects.map((p) => {
            const pr = progressOf(tasks.filter((t) => t.projectId === p.id));
            return (
              <li key={p.id}>
                <Link
                  href={`/dashboard/projects/${p.id}`}
                  className="block px-4 py-3 transition-colors outline-none hover:bg-muted/60 focus-visible:bg-muted/60 active:bg-muted"
                >
                  <span className="flex items-center gap-2.5">
                    <ProjectMark name={p.name} className="size-6 text-[9.5px]" />
                    <span title={p.name} className="min-w-0 flex-1 truncate text-sm font-medium">
                      {p.name}
                    </span>
                    <span className="font-mono text-xs tabular-nums text-muted-foreground">
                      {pr.done}/{pr.total}
                    </span>
                  </span>
                  <TaskProgress percent={pr.percent} className="mt-2.5" />
                </Link>
              </li>
            );
          })}
        </ul>
      )}
    </Card>
  );
}
