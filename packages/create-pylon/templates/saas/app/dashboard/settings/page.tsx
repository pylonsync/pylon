import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import type { AccountInfo, OrgInfo, OrgMemberRow } from "@/lib/workspace";
import { SettingsView } from "../settings-view";

export const metadata: Metadata = {
  title: "Settings — Acme",
  robots: "noindex",
};

// `/dashboard/settings`: the workspace name (owners and admins rename it),
// the person's own account, and the deletes. The active workspace, the
// account, and the member count are resolved on the server, so the page
// paints with real values on the first byte. Auth gate and shell chrome come
// from the dashboard layout.
export default function SettingsPage({ auth, response, serverData }: PageProps) {
  if (!auth.tenant_id) {
    response.redirect("/dashboard");
    return null;
  }
  // Every read is started before the first use(): calling them one at a time
  // makes each wait for the last, since use() suspends on the first pending
  // thenable. Never Promise.all them: a new pending promise each render means
  // the page never returns (React error #482).
  const orgPromise = serverData.get<OrgInfo>("Org", auth.tenant_id);
  const mePromise = serverData.get<AccountInfo>("User", auth.user_id!);
  const membersPromise = serverData.list<OrgMemberRow>("OrgMember");

  const org = use(orgPromise);
  const me = use(mePromise);
  const memberCount = use(membersPromise).filter((m) => m.orgId === auth.tenant_id).length;
  return <SettingsView org={org} role={auth.roles?.[0] ?? ""} memberCount={memberCount} me={me} />;
}
