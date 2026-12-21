"use client";

import { callFn, useRouter } from "@pylonsync/react";
import { renameOrg, useAuth } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { NoWorkspace } from "@/components/dashboard/no-workspace";
import { SettingsPage } from "@/components/settings/settings-page";
import { errorText } from "@/lib/errors";
import type { AccountInfo, OrgInfo } from "@/lib/workspace";

async function postAuth(path: string, method: string, body?: unknown): Promise<void> {
  const res = await fetch(path, {
    method,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
    credentials: "include",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    const data = (await res.json().catch(() => ({}))) as { error?: { message?: string } };
    throw new Error(data.error?.message ?? `The request failed (${res.status}).`);
  }
}

/**
 * Settings with the writes. The display name saves through `updateProfile`;
 * the password change and account delete are the framework's own auth
 * routes; rename and delete use the owner- and admin-gated workspace API.
 */
export function SettingsView({
  org,
  role,
  memberCount,
  me,
}: {
  org: OrgInfo | null;
  role: string;
  memberCount: number;
  me: AccountInfo | null;
}) {
  const router = useRouter();
  const { clearOrg } = useAuth();
  if (!org) return <NoWorkspace />;

  return (
    <SettingsPage
      org={org}
      role={role}
      memberCount={memberCount}
      me={me}
      onRename={async (name) => {
        try {
          await renameOrg(org.id, name);
        } catch {
          throw new Error("The workspace was not renamed. Only owners and admins can rename it.");
        }
        toast.success("Workspace renamed");
        // The sidebar and this page read the name in the server render.
        router.refresh();
      }}
      onSaveName={async (displayName) => {
        try {
          await callFn("updateProfile", { displayName });
        } catch (err) {
          throw new Error(errorText(err));
        }
        toast.success("Display name saved");
        router.refresh();
      }}
      onChangePassword={async (currentPassword, newPassword) => {
        await postAuth("/api/auth/password/change", "POST", { currentPassword, newPassword });
        toast.success("Password changed", { description: "Your other devices are signed out." });
      }}
      onDeleteWorkspace={async () => {
        // deleteWorkspace also deletes the projects and tasks. The
        // framework's deleteOrg removes only the Org and its members.
        try {
          await callFn("deleteWorkspace", { orgId: org.id });
        } catch (err) {
          throw new Error(errorText(err));
        }
        // Drop the active workspace; /dashboard then opens another one or
        // starts onboarding.
        await clearOrg();
        window.location.assign("/dashboard");
      }}
      onDeleteAccount={async () => {
        await postAuth("/api/auth/account", "DELETE");
        window.location.assign("/");
      }}
    />
  );
}
