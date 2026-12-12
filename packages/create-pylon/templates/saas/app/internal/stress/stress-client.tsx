"use client";

import React, { useMemo } from "react";
import { DashboardShell } from "@/components/dashboard-shell";
import { Overview } from "@/app/dashboard/overview-client";
import { ProjectsPage } from "@/app/dashboard/projects-client";
import { Board } from "@/app/dashboard/board-client";
import { StaticRows } from "@/lib/use-live";
import {
  DATASETS,
  DATASET_LABEL,
  shellProjects,
  stressData,
  type Dataset,
} from "@/lib/stress-data";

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
  const data = useMemo(
    () => stressData(dataset, new Date(`${today}T12:00:00Z`)),
    [dataset, today],
  );
  const tenantId = data.projects[0]?.orgId ?? "stress-org";
  const boardProject = data.projects.find((p) => p.status !== "archived");
  const title =
    view === "board" && boardProject ? boardProject.name : VIEW_LABEL[view];

  let body: React.ReactNode;
  if (view === "overview") {
    body = (
      <Overview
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
    body = <ProjectsPage tenantId={tenantId} projects={data.projects} tasks={data.tasks} />;
  } else if (boardProject) {
    body = <Board tenantId={tenantId} project={boardProject} tasks={data.tasks} today={today} />;
  } else {
    body = <p className="text-[13px] text-zinc-500">This data set has no active project.</p>;
  }

  return (
    <StaticRows>
      <DashboardShell
        active={view === "overview" ? "overview" : "projects"}
        title={title}
        parent={view === "board" ? { label: "Projects", href: "#" } : undefined}
        activeProjectId={view === "board" ? boardProject?.id : undefined}
        tenantId={tenantId}
        userId={data.userId}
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

// Dev chrome, not part of the design under test: plain and fixed to the
// bottom center. Each segment is a link, so a reload keeps the selection.
function StressToggle({ dataset, view }: { dataset: Dataset; view: StressView }) {
  const seg = (active: boolean) =>
    "rounded-full px-2.5 py-1 " +
    (active ? "bg-white text-zinc-900 shadow-[0_1px_2px_rgba(0,0,0,0.15)]" : "text-zinc-600");
  return (
    <div
      className="fixed bottom-[calc(1rem+env(safe-area-inset-bottom,0px))] left-1/2 z-50 flex max-w-[calc(100vw-1rem)] -translate-x-1/2 flex-wrap items-center justify-center gap-1 rounded-2xl bg-zinc-200/95 p-1 text-[12px] font-medium"
      style={{ fontFamily: "system-ui, sans-serif" }}
    >
      <div className="flex flex-wrap gap-0.5">
        {DATASETS.map((d) => (
          <a key={d} href={`?data=${d}&view=${view}`} aria-current={d === dataset} className={seg(d === dataset)}>
            {DATASET_LABEL[d]}
          </a>
        ))}
      </div>
      <div className="flex gap-0.5">
        {VIEWS.map((v) => (
          <a key={v} href={`?data=${dataset}&view=${v}`} aria-current={v === view} className={seg(v === view)}>
            {VIEW_LABEL[v]}
          </a>
        ))}
      </div>
    </div>
  );
}
