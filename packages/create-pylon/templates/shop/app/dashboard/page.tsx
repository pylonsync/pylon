import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { DashboardView } from "./dashboard-view";

export const metadata: Metadata = {
  title: `Dashboard — ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/page.tsx` → `/dashboard`. Sits outside the `(marketing)`
// group, so it renders bare in the root shell. The server checks the session
// before any HTML is sent: anonymous visitors and guest sessions (guest_… ids)
// go to /login. Whether this account is the OWNER is checked by
// `ordersForOwner` (PYLON_OWNER_EMAIL), so a non-owner sees a notice, not data.
export default function DashboardPage({ auth, response, serverData }: PageProps) {
  if (!auth.user_id || auth.user_id.startsWith("guest_")) {
    response.redirect("/login");
    return null;
  }
  const me = use(serverData.get<{ email?: string }>("User", auth.user_id));
  return <DashboardView email={me?.email ?? ""} />;
}
