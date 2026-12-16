import { use, type ReactNode } from "react";
import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { ArrowUpRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { siteConfig } from "@/lib/site.config";
import { WRAP } from "@/components/marketing";
import { DashboardAccount, DirectoryDashboard } from "./dashboard-client";

export const metadata: Metadata = {
  title: `Dashboard, ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/page.tsx` → `/dashboard`. Server-side auth gate only: any
// signed-in user can load the shell. The OWNER gate (a directory has one
// curator: only PYLON_OWNER_EMAIL may see submissions) is in the
// `submissionsForOwner` function, which checks `ctx.env.PYLON_OWNER_EMAIL`,
// the server env. A non-owner sees an owner-only notice when that call is
// denied. (The function reads the env, not this page: an SSR page render
// can't reliably read arbitrary `process.env`.)
export default function DashboardPage({ auth, response, serverData }: PageProps) {
  // Anonymous visitors and guest sessions (guest_… ids) go to /login. The
  // dashboard is for the signed-in owner only.
  if (!auth.user_id || auth.user_id.startsWith("guest_")) {
    response.redirect("/login");
    return null;
  }

  // The User self-read policy lets the signed-in user read their own row: the
  // email in the account menu and in the owner-only notice.
  const me = use(serverData.get<{ email?: string }>("User", auth.user_id));
  const email = me?.email ?? "";

  return (
    <Shell email={email}>
      <DirectoryDashboard userEmail={email} />
    </Shell>
  );
}

// The dashboard frame in the site's own look: the directory name, a link back
// to the site, and the account menu.
function Shell({ email, children }: { email: string; children: ReactNode }) {
  const { brand } = siteConfig;
  return (
    <div className="flex min-h-screen flex-col bg-background">
      <header className="border-b">
        <div className={`${WRAP} flex h-12 items-center justify-between gap-3`}>
          <div className="flex min-w-0 items-baseline gap-2.5">
            <Link href="/" className="truncate text-[15px] font-semibold">
              {brand.name}
            </Link>
            <span className="font-mono text-xs text-muted-foreground">curator</span>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="ghost" size="sm" render={<Link href="/" />}>
              View site
              <ArrowUpRight data-icon="inline-end" />
            </Button>
            <DashboardAccount email={email} />
          </div>
        </div>
      </header>
      <main className="flex-1">
        <div className={`${WRAP} py-10`}>{children}</div>
      </main>
    </div>
  );
}
