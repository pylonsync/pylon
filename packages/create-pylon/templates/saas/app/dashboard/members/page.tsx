import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { MEMBER_SKELETON_ROWS, type OrgMemberRow } from "@/lib/workspace";
import { MembersView } from "../members-view";

export const metadata: Metadata = {
  title: "Members — Acme",
  robots: "noindex",
};

// `/dashboard/members`: the active workspace's roster and invites. The roster
// (with real emails) loads on the client from the framework's members
// endpoint; invites are limited to owners and admins here and on the server.
// The page reads at most one more row than the placeholder shows, so the
// placeholder rows match the roster without reading the whole roster twice.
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
    <MembersView
      orgId={auth.tenant_id}
      memberCount={memberCount}
      currentUserId={auth.user_id!}
      role={auth.roles?.[0] ?? ""}
    />
  );
}
