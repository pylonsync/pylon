import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { DashboardView } from "./dashboard-view";

export const metadata: Metadata = {
  title: `Dashboard — ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/page.tsx` → `/dashboard`. The page checks sign-in on the
// server. The OWNER check (only PYLON_OWNER_EMAIL sees bookings and customer
// details) is in the `bookingsForOwner` function, through `ctx.env`. Another
// account gets an "owner only" notice. Reading `auth` here turns off caching
// for the page, which is correct: the dashboard is private and noindex.
export default function DashboardPage({ auth, response, serverData }: PageProps) {
  // Anonymous visitors and guest sessions (guest_… ids) go to the sign-in page.
  if (!auth.user_id || auth.user_id.startsWith("guest_")) {
    response.redirect("/login");
    return null;
  }
  const me = use(serverData.get<{ email?: string }>("User", auth.user_id));
  return <DashboardView email={me?.email ?? ""} />;
}
