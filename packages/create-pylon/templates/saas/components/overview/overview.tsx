"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { ArrowRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { formatCount, plural } from "@/lib/format";
import type { OverviewData } from "@/lib/overview";
import { FREE_PROJECT_LIMIT } from "@/lib/plans";
import type { Project } from "@/lib/projects";
import { EmptyWorkspace } from "./empty-workspace";
import { ProjectProgressList } from "./project-progress-list";
import { RecentlyDone } from "./recently-done";
import { SetupChecklist, type SetupState } from "./setup-checklist";
import { StatGrid } from "./stat-grid";
import { UpNext, type UpNextScope } from "./up-next";

/**
 * The Overview: a greeting, the getting-started steps, the headline numbers,
 * the next open tasks, project progress, and recent work. It renders from
 * props; `app/dashboard/overview-view.tsx` supplies live data.
 */
export function Overview({
  firstName,
  projects,
  data,
  memberCount,
  plan,
  today,
  canSeed,
  seeding,
  setup,
  onSeed,
  onDismissSetup,
}: {
  firstName: string;
  /** Every project in the workspace, archived included. */
  projects: Project[];
  data: OverviewData;
  memberCount: number;
  plan: string;
  today: string;
  canSeed: boolean;
  seeding: boolean;
  /** null when the steps are hidden. */
  setup: SetupState | null;
  onSeed: () => void;
  onDismissSetup: () => void;
}) {
  const [scope, setScope] = useState<UpNextScope>("everyone");
  const projectNames = new Map(projects.map((p) => [p.id, p.name]));
  const greeting = firstName ? `Welcome back, ${firstName}` : "Welcome back";
  const summary =
    data.active.length === 0
      ? "Create a project to start tracking work."
      : `${plural(data.openCount, "open task")} in ${plural(data.active.length, "active project")}.`;

  return (
    <div className="mx-auto max-w-[1080px] space-y-8">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div className="min-w-0">
          <h1 className="text-xl font-semibold tracking-tight [overflow-wrap:anywhere]">{greeting}</h1>
          <p className="mt-1 text-sm text-muted-foreground">{summary}</p>
        </div>
        {data.active.length > 0 ? (
          <Button variant="outline" render={<Link href="/dashboard/projects" />}>
            All projects
            <ArrowRight data-icon="inline-end" />
          </Button>
        ) : null}
      </div>

      {setup ? <SetupChecklist state={setup} onDismiss={onDismissSetup} /> : null}

      {projects.length === 0 ? (
        <EmptyWorkspace canSeed={canSeed} seeding={seeding} onSeed={onSeed} />
      ) : (
        <>
          <StatGrid
            stats={[
              { label: "Open tasks", value: formatCount(data.openCount), note: `${formatCount(data.doneCount)} done` },
              {
                label: "Due in 7 days",
                value: formatCount(data.dueThisWeek),
                note: data.overdue > 0 ? `${formatCount(data.overdue)} overdue` : "None overdue",
                alert: data.overdue > 0,
              },
              { label: "Done this week", value: formatCount(data.doneThisWeek), note: "Last 7 days" },
              {
                label: "Plan",
                value: <span className="capitalize">{plan}</span>,
                note:
                  plan === "free" ? (
                    <Link href="/dashboard/billing" className="underline-offset-2 hover:text-foreground hover:underline">
                      {data.active.length} of {FREE_PROJECT_LIMIT} projects used
                    </Link>
                  ) : (
                    plural(memberCount, "member")
                  ),
              },
            ]}
          />

          <div className="grid gap-6 lg:grid-cols-[minmax(0,1.55fr)_minmax(0,1fr)]">
            <UpNext
              everyone={data.upNext.everyone}
              mine={data.upNext.mine}
              mineCount={data.mineCount}
              projectNames={projectNames}
              today={today}
              scope={scope}
              onScopeChange={setScope}
            />
            <div className="min-w-0 space-y-6">
              <ProjectProgressList projects={data.active} tasks={data.tasks} />
              {data.recent.length > 0 ? <RecentlyDone tasks={data.recent} today={today} /> : null}
            </div>
          </div>
        </>
      )}
    </div>
  );
}
