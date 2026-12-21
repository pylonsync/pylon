"use client";

import { useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { createInvite, createOrg, renameOrg } from "@pylonsync/client";
import { PlanStep } from "@/components/onboarding/plan-step";
import { ProjectStep } from "@/components/onboarding/project-step";
import { TeamStep } from "@/components/onboarding/team-step";
import { WizardFrame } from "@/components/onboarding/wizard-frame";
import { WorkspaceStep } from "@/components/onboarding/workspace-step";
import { errorText } from "@/lib/errors";
import { nameFromEmail } from "@/lib/names";

type Step = "workspace" | "team" | "project" | "plan";
const ORDER: Step[] = ["workspace", "team", "project", "plan"];

/**
 * Four short steps, each one decision, each one after the first can be
 * skipped:
 *
 *   1. Workspace name  → creates the org and makes it the active tenant; also
 *                        asks for the person's name when the account has none
 *   2. Invite the team → up to three emails, or skip
 *   3. First project   → a named project, or the sample projects from
 *                        lib/sample-workspace.ts, so the dashboard is not empty
 *   4. Plan            → start the Pro trial (Stripe Checkout) or stay free
 *
 * Step 1 creates the workspace, so a closed tab still leaves a usable
 * account; the dashboard sends the person back here until step 4 stamps
 * `Org.onboardedAt`.
 */
export function OnboardingWizard({
  org,
  email,
  displayName,
}: {
  org: { id: string; name: string } | null;
  email: string;
  displayName: string;
}) {
  const askPerson = !displayName.trim();
  const [orgId, setOrgId] = useState<string | null>(org?.id ?? null);
  const [step, setStep] = useState<Step>("workspace");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function run(fn: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  function saveWorkspace(name: string, person: string) {
    void run(async () => {
      if (askPerson) await callFn("updateProfile", { displayName: person });
      if (orgId) {
        await renameOrg(orgId, name);
      } else {
        const created = await createOrg(name);
        setOrgId(created.id);
        await db.sync.selectOrg(created.id);
      }
      setStep("team");
    });
  }

  function sendInvites(emails: string[]) {
    void run(async () => {
      if (orgId) {
        for (const address of emails) await createInvite(orgId, address, "member");
      }
      setStep("project");
    });
  }

  function createFirstProject(name: string) {
    if (!orgId) return;
    void run(async () => {
      await callFn("createProject", { orgId, name });
      setStep("plan");
    });
  }

  function addSampleProjects() {
    if (!orgId) return;
    void run(async () => {
      const res = await callFn<{ seeded: boolean }>("seedWorkspace", { orgId });
      if (!res.seeded) throw new Error("This workspace has projects, so the app did not add the samples.");
      setStep("plan");
    });
  }

  function finish(startTrial: boolean) {
    if (!orgId) return;
    void run(async () => {
      await callFn("completeOnboarding", { orgId });
      if (startTrial) {
        const origin = window.location.origin;
        const res = await callFn<{ url: string }>("createCheckoutSession", {
          plan: "pro",
          referenceId: orgId,
          annual: true,
          successUrl: `${origin}/dashboard?welcome=1`,
          cancelUrl: `${origin}/dashboard/billing`,
        });
        window.location.assign(res.url);
        return;
      }
      window.location.assign("/dashboard?welcome=1");
    });
  }

  return (
    <WizardFrame step={ORDER.indexOf(step)} steps={ORDER.length} error={error}>
      {step === "workspace" ? (
        <WorkspaceStep
          initialName={org?.name ?? suggestName(email)}
          initialPerson={askPerson ? nameFromEmail(email) : displayName}
          askPerson={askPerson}
          busy={busy}
          onSubmit={saveWorkspace}
        />
      ) : step === "team" ? (
        <TeamStep busy={busy} onSubmit={sendInvites} onSkip={() => setStep("project")} />
      ) : step === "project" ? (
        <ProjectStep
          busy={busy}
          onCreate={createFirstProject}
          onSamples={addSampleProjects}
          onSkip={() => setStep("plan")}
        />
      ) : (
        <PlanStep busy={busy} onTrial={() => finish(true)} onFree={() => finish(false)} />
      )}
    </WizardFrame>
  );
}

/** "jane@northwind.com" → "Northwind". A starting point the person can edit. */
export function suggestName(email: string): string {
  const domain = email.split("@")[1]?.split(".")[0] ?? "";
  if (!domain || ["gmail", "yahoo", "outlook", "hotmail", "icloud", "proton", "me", "example"].includes(domain)) {
    return "";
  }
  return domain.charAt(0).toUpperCase() + domain.slice(1);
}
