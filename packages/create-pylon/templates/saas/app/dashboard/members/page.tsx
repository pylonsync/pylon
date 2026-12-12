import React, { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { Members, MEMBER_SKELETON_ROWS, type OrgMemberRow } from "../dashboard-client";

export const metadata: Metadata = {
  title: "Members — Acme",
  robots: "noindex",
};

// `/dashboard/members` — the active org's roster + invites. The roster (with
// real emails) is loaded client-side from the framework's org-members endpoint;
// invites are gated to owners/admins both here and on the server. Auth gate +
// shell chrome come from the dashboard layout. The page reads up to one more
// row than the skeleton shows, so the loading rows match the roster that
// replaces them without loading the whole roster twice.
export default function MembersPage({ auth, response, serverData }: PageProps) {
  if (!auth.tenant_id) {
    response.redirect("/dashboard");
    return null;
  }
  const memberCount = use(
    serverData.query<OrgMemberRow>("OrgMember", {
      orgId: auth.tenant_id,
      $limit: MEMBER_SKELETON_ROWS + 1,
    }),
  ).length;
  return (
    <Members
      tenantId={auth.tenant_id}
      memberCount={memberCount}
      currentUserId={auth.user_id!}
      role={auth.roles?.[0] ?? ""}
    />
  );
}
