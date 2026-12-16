"use client";

import { Card, CardHeader, CardTitle } from "@/components/ui/card";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { formatCount } from "@/lib/format";
import type { TaskRow } from "@/lib/tasks";
import { TaskLine } from "./task-line";

export type UpNextScope = "everyone" | "mine";

/** Open tasks by due date, for everyone or for the signed-in person. */
export function UpNext({
  everyone,
  mine,
  mineCount,
  projectNames,
  today,
  scope,
  onScopeChange,
}: {
  everyone: TaskRow[];
  mine: TaskRow[];
  mineCount: number;
  projectNames: Map<string, string>;
  today: string;
  scope: UpNextScope;
  onScopeChange: (scope: UpNextScope) => void;
}) {
  return (
    <Card className="min-w-0 gap-0 self-start py-0">
      <Tabs value={scope} onValueChange={(value) => onScopeChange(value as UpNextScope)} className="gap-0">
        <CardHeader className="flex items-center justify-between gap-3 border-b py-2.5">
          <CardTitle className="text-sm font-semibold">Up next</CardTitle>
          <TabsList aria-label="Whose tasks">
            <TabsTrigger value="everyone" className="px-2 text-xs">
              Everyone
            </TabsTrigger>
            <TabsTrigger value="mine" className="px-2 text-xs">
              Assigned to me
              <span className="font-mono text-[11px] tabular-nums text-muted-foreground">{formatCount(mineCount)}</span>
            </TabsTrigger>
          </TabsList>
        </CardHeader>
        <TabsContent value="everyone">
          <TaskList tasks={everyone} empty="No open tasks." projectNames={projectNames} today={today} />
        </TabsContent>
        <TabsContent value="mine">
          <TaskList tasks={mine} empty="No open tasks are assigned to you." projectNames={projectNames} today={today} />
        </TabsContent>
      </Tabs>
    </Card>
  );
}

function TaskList({
  tasks,
  empty,
  projectNames,
  today,
}: {
  tasks: TaskRow[];
  empty: string;
  projectNames: Map<string, string>;
  today: string;
}) {
  if (tasks.length === 0) {
    return <p className="px-4 py-10 text-center text-sm text-muted-foreground">{empty}</p>;
  }
  return (
    <ul className="divide-y">
      {tasks.map((t) => (
        <li key={t.id}>
          <TaskLine task={t} projectName={projectNames.get(t.projectId)} today={today} />
        </li>
      ))}
    </ul>
  );
}
