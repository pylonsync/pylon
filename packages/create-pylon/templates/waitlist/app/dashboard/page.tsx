import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { DashboardShell } from "./dashboard-client";

export const metadata: Metadata = {
  title: `Dashboard · ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/page.tsx` is `/dashboard`. This page only checks that someone
// is signed in. The owner gate is in the `waitlistStats` function, which
// compares the session email with `ctx.env.PYLON_OWNER_EMAIL` on the server.
// A non-owner sees an "owner only" notice. (An SSR page cannot reliably read
// `process.env`, so the env check stays in the function.)
export default function DashboardPage({ auth, response, serverData }: PageProps) {
  // Anonymous visitors and guest sessions (guest_… ids) go to /login.
  if (!auth.user_id || auth.user_id.startsWith("guest_")) {
    response.redirect("/login");
    return null;
  }

  // The User policy lets a signed-in user read their own row, for the email
  // in the account menu and on the owner-only notice.
  const me = use(serverData.get<{ email?: string }>("User", auth.user_id));
  const email = me?.email ?? "";

  return <DashboardShell brandName={siteConfig.brand.name} email={email} />;
}
