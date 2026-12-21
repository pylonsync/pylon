"use client";

import { useState } from "react";
import { callFn } from "@pylonsync/react";
import { toast } from "@/components/ui/toast";
import { Overview } from "@/components/overview/overview";
import type { SetupState } from "@/components/overview/setup-checklist";
import { errorText } from "@/lib/errors";
import { reportFailure } from "@/lib/report-failure";
import { overviewData } from "@/lib/overview";
import type { Project } from "@/lib/projects";
import type { TaskRow } from "@/lib/tasks";
import { useLiveRows, usePreview } from "@/lib/use-live";

/**
 * The Overview with live data. Projects and tasks start from the server
 * render and stay live through sync, so a task finished in another tab or by
 * a teammate updates the counts without a reload.
 */
export function OverviewView({
  tenantId,
  userId,
  firstName,
  projects: initialProjects,
  tasks: initialTasks,
  memberCount,
  plan,
  today,
  canSeed,
  setup,
}: {
  tenantId: string;
  userId: string;
  firstName: string;
  projects: Project[];
  tasks: TaskRow[];
  memberCount: number;
  plan: string;
  /** `YYYY-MM-DD` from the server render. */
  today: string;
  /** Owners and admins may add the sample projects to an empty workspace. */
  canSeed: boolean;
  /** Getting-started state; null once the checklist is dismissed. */
  setup: SetupState | null;
}) {
  const preview = usePreview();
  const projects = useLiveRows<Project>("Project", initialProjects, tenantId);
  const tasks = useLiveRows<TaskRow>("Task", initialTasks, tenantId);
  const [seeding, setSeeding] = useState(false);
  const [setupHidden, setSetupHidden] = useState(false);
  const data = overviewData(projects, tasks, userId, today);

  async function seed() {
    if (preview) return;
    setSeeding(true);
    try {
      const res = await callFn<{ seeded: boolean }>("seedWorkspace", { orgId: tenantId });
      if (res.seeded) toast.success("Sample projects added");
      else toast("No sample projects added", { description: "This workspace already has projects." });
    } catch (err) {
      toast.error("The sample projects were not added", { description: errorText(err) });
    } finally {
      setSeeding(false);
    }
  }

  async function dismissSetup() {
    setSetupHidden(true);
    if (preview || !setup) return;
    try {
      await reportFailure("The setup steps did not hide", () => callFn("dismissSetup", { orgId: setup.orgId }));
    } catch {
      setSetupHidden(false);
    }
  }

  // The steps tick off from live rows, and the list hides itself when all are done.
  const liveSetup: SetupState | null =
    setup && !setupHidden
      ? { ...setup, hasProject: setup.hasProject || projects.length > 0 }
      : null;
  const allDone = liveSetup ? liveSetup.hasProject && liveSetup.hasTeammate && liveSetup.hasBilling : true;

  return (
    <Overview
      firstName={firstName}
      projects={projects}
      data={data}
      memberCount={memberCount}
      plan={plan}
      today={today}
      canSeed={canSeed}
      seeding={seeding}
      setup={allDone ? null : liveSetup}
      onSeed={() => void seed()}
      onDismissSetup={() => void dismissSetup()}
    />
  );
}
