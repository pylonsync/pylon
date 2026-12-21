"use client";

import { useState, type ReactNode } from "react";
import { useRouter } from "@pylonsync/react";
import { createOrg, listOrgs, useAuth } from "@pylonsync/client";
import { AppShell } from "@/components/dashboard/app-shell";
import { CreateWorkspaceDialog } from "@/components/dashboard/create-workspace-dialog";
import type { NavKey, ShellProject } from "@/components/dashboard/nav";
import type { WorkspaceOption } from "@/components/dashboard/workspace-switcher";
import { toast } from "@/components/ui/toast";
import { errorText } from "@/lib/errors";
import { reportFailure } from "@/lib/report-failure";
import { useLiveRows, usePreview } from "@/lib/use-live";
import { createAndOpenWorkspace } from "@/lib/workspace";

/**
 * The dashboard chrome with its session controls: the workspace switcher,
 * the new-workspace dialog, and sign-out. `app/dashboard/layout.tsx` resolves
 * every prop on the server, so the first paint has the real names. Inside
 * <StaticRows> (the stress page) the menus show but do not open.
 */
export function DashboardShell({
  active,
  title,
  parent,
  activeProjectId,
  tenantId,
  userName,
  userEmail,
  orgName,
  projects,
  children,
}: {
  active: NavKey;
  title: string;
  parent?: { label: string; href: string };
  activeProjectId?: string;
  tenantId: string;
  userName: string;
  userEmail: string;
  orgName?: string;
  projects: ShellProject[];
  children: ReactNode;
}) {
  const router = useRouter();
  const preview = usePreview();
  const { selectOrg, signOut } = useAuth();
  const [workspaces, setWorkspaces] = useState<WorkspaceOption[] | null>(null);
  const [creating, setCreating] = useState(false);
  const live = useLiveRows<ShellProject>("Project", projects, tenantId)
    .filter((p) => (p.status ?? "active") !== "archived")
    .sort((a, b) => a.name.localeCompare(b.name, "en"));

  async function loadWorkspaces() {
    try {
      const orgs = await reportFailure("The workspaces did not load", listOrgs);
      setWorkspaces(orgs.map((o) => ({ id: o.id, name: o.name, role: o.role })));
    } catch {
      setWorkspaces([]);
    }
  }

  // Switching workspaces re-renders the dashboard for the new tenant.
  // router.push fetches the server-rendered page again without a full reload.
  async function switchTo(id: string) {
    await reportFailure("The workspace did not open", () => selectOrg(id));
    router.push("/dashboard");
  }

  // A failed create rejects, and the dialog shows the error. After a
  // successful create the dialog closes even when the switch fails, so a
  // second submit cannot make a second workspace.
  async function create(name: string) {
    const { openError } = await createAndOpenWorkspace(name, { createOrg, selectOrg });
    setCreating(false);
    setWorkspaces(null);
    if (openError) {
      toast.error("The new workspace did not open", {
        description: `${errorText(openError)} Select it in the workspace menu.`,
      });
      return;
    }
    // The dashboard sends a new workspace through onboarding.
    router.push("/dashboard");
  }

  return (
    <>
      <AppShell
        title={title}
        parent={parent}
        sidebar={{
          active,
          activeProjectId,
          workspace: { id: tenantId, name: orgName ?? "", options: workspaces },
          projects: live,
          user: { name: userName, email: userEmail },
          preview,
          onLoadWorkspaces: () => void loadWorkspaces(),
          onSelectWorkspace: (id) => void switchTo(id).catch(() => {}),
          onCreateWorkspace: () => setCreating(true),
          onViewSite: () => window.location.assign("/"),
          onSignOut: () => {
            void reportFailure("You are still signed in", signOut)
              .then(() => window.location.assign("/"))
              .catch(() => {});
          },
        }}
      >
        {children}
      </AppShell>
      <CreateWorkspaceDialog open={creating} onOpenChange={setCreating} onCreate={create} />
    </>
  );
}
