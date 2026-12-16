"use client";

import { useMemo, type ReactNode } from "react";
import { Link } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import { BoardView } from "@/app/dashboard/board-view";
import { OverviewView } from "@/app/dashboard/overview-view";
import { ProjectsView } from "@/app/dashboard/projects-view";
import { DashboardShell } from "@/app/dashboard/shell";
import { StaticRows } from "@/lib/use-live";
import { DATASETS, DATASET_LABEL, shellProjects, stressData, type Dataset } from "@/lib/stress-data";

const VIEWS = ["overview", "projects", "board"] as const;
export type StressView = (typeof VIEWS)[number];

const VIEW_LABEL: Record<StressView, string> = {
  overview: "Overview",
  projects: "Projects",
  board: "Board",
};

export function isStressView(value: unknown): value is StressView {
  return typeof value === "string" && (VIEWS as readonly string[]).includes(value);
}

export function StressView({
  dataset,
  view,
  today,
}: {
  dataset: Dataset;
  view: StressView;
  /** `YYYY-MM-DD` from the server render, so both renders build the same rows. */
  today: string;
}) {
  const data = useMemo(() => stressData(dataset, new Date(`${today}T12:00:00Z`)), [dataset, today]);
  const tenantId = data.projects[0]?.orgId ?? "stress-org";
  const boardProject = data.projects.find((p) => p.status !== "archived");
  const title = view === "board" && boardProject ? boardProject.name : VIEW_LABEL[view];

  let body: ReactNode;
  if (view === "overview") {
    body = (
      <OverviewView
        tenantId={tenantId}
        userId={data.userId}
        firstName={data.userName.split(/\s+/)[0] ?? ""}
        projects={data.projects}
        tasks={data.tasks}
        memberCount={data.memberCount}
        plan={data.plan}
        today={today}
        canSeed
        setup={null}
      />
    );
  } else if (view === "projects") {
    body = <ProjectsView tenantId={tenantId} projects={data.projects} tasks={data.tasks} />;
  } else if (boardProject) {
    body = <BoardView tenantId={tenantId} project={boardProject} tasks={data.tasks} today={today} />;
  } else {
    body = <p className="text-sm text-muted-foreground">This data set has no active project.</p>;
  }

  return (
    <StaticRows>
      <DashboardShell
        active={view === "overview" ? "overview" : "projects"}
        title={title}
        parent={view === "board" ? { label: "Projects", href: `?data=${dataset}&view=projects` } : undefined}
        activeProjectId={view === "board" ? boardProject?.id : undefined}
        tenantId={tenantId}
        userName={data.userName}
        userEmail={data.userEmail}
        orgName={data.orgName}
        projects={shellProjects(data)}
      >
        {body}
      </DashboardShell>
      <StressToggle dataset={dataset} view={view} />
    </StaticRows>
  );
}

// Dev controls, not part of the design under test: fixed to the bottom
// center. Each segment is a link, so a reload keeps the selection.
function StressToggle({ dataset, view }: { dataset: Dataset; view: StressView }) {
  return (
    <div className="fixed bottom-[calc(1rem+env(safe-area-inset-bottom,0px))] left-1/2 z-50 flex max-w-[calc(100vw-1rem)] -translate-x-1/2 flex-wrap items-center justify-center gap-1.5 rounded-xl bg-popover p-1.5 shadow-lg ring-1 ring-foreground/10">
      <ButtonGroup aria-label="Data set" className="flex-wrap">
        {DATASETS.map((d) => (
          <Button
            key={d}
            size="xs"
            variant={d === dataset ? "default" : "outline"}
            aria-current={d === dataset}
            render={<Link href={`?data=${d}&view=${view}`} />}
          >
            {DATASET_LABEL[d]}
          </Button>
        ))}
      </ButtonGroup>
      <ButtonGroup aria-label="View">
        {VIEWS.map((v) => (
          <Button
            key={v}
            size="xs"
            variant={v === view ? "default" : "outline"}
            aria-current={v === view}
            render={<Link href={`?data=${dataset}&view=${v}`} />}
          >
            {VIEW_LABEL[v]}
          </Button>
        ))}
      </ButtonGroup>
    </div>
  );
}
