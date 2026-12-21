"use client";

import { useEffect, useState } from "react";
import { db, callFn, Link } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { ArrowUpRight, CircleAlert } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Toaster, toast } from "@/components/ui/toast";
import { DashboardSkeleton } from "@/components/dashboard/dashboard-skeleton";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { UserMenu } from "@/components/dashboard/user-menu";
import { WaitlistOverview } from "@/components/dashboard/waitlist-overview";
import { signupsCsv } from "@/lib/format";
import { reportFailure } from "@/lib/report-failure";
import { requestDemoSignups } from "@/lib/seed-demo";
import type { WaitlistStatsData, WaitlistStatsResult, SignupRow } from "@/lib/stats";

// The owner's live dashboard, and the only part of it that calls Pylon.
//
// It stays live through the same public aggregate as the landing page:
// `db.useQuery("WaitlistStat")` re-renders when the count changes, in any tab.
// The emails never sync. They come from the owner-gated `waitlistStats`
// function, called on mount and again when the live count changes, so PII
// only travels through that call.
export function WaitlistDashboard({ userEmail }: { userEmail: string }) {
  const { data: statRows } = db.useQuery<{ id: string; count: number }>("WaitlistStat");
  const liveCount = statRows.length > 0 ? statRows[0].count : 0;

  const [data, setData] = useState<WaitlistStatsData | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // In `pylon dev` an empty waitlist gets demo signups (functions/seedDemo.ts).
  // On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo signups were not added", () => requestDemoSignups()).catch(() => {});
  }, []);

  useEffect(() => {
    let cancelled = false;
    callFn<WaitlistStatsResult>("waitlistStats", {})
      .then((result) => {
        if (cancelled) return;
        // The owner gate (PYLON_OWNER_EMAIL) is in the function. A non-owner
        // gets `{ authorized: false }` and no data.
        if (!result.authorized) {
          setDenied(true);
        } else {
          setData(result);
          setError(null);
          setDenied(false);
        }
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
    // Fetch again when a new signup changes the live count.
  }, [liveCount]);

  if (denied) return <OwnerOnly email={userEmail} />;
  if (error) {
    return (
      <Alert variant="destructive">
        <CircleAlert />
        <AlertTitle>The signups did not load</AlertTitle>
        <AlertDescription>{error}</AlertDescription>
      </Alert>
    );
  }
  if (!data) return <DashboardSkeleton />;

  return <WaitlistOverview data={data} onExport={() => exportCsv(data.signups)} />;
}

/**
 * The dashboard frame: the brand name, a link back to the public site, the
 * account menu, and the dashboard. Sign-out removes the dashboard first, so
 * nothing calls `waitlistStats` after the session ends.
 */
export function DashboardShell({ brandName, email }: { brandName: string; email: string }) {
  const { signOut } = useAuth();
  const [signingOut, setSigningOut] = useState(false);

  return (
    <div className="flex min-h-dvh flex-col">
      <header className="border-b">
        <div className="mx-auto flex h-16 w-full max-w-5xl items-center justify-between gap-3 px-6">
          <div className="flex items-baseline gap-2.5">
            <Link href="/" className="font-display text-[17px] font-bold tracking-tight">
              {brandName}
            </Link>
            <span className="font-mono-ui text-xs text-muted-foreground">owner</span>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="ghost" className="text-muted-foreground" render={<Link href="/" />}>
              View site
              <ArrowUpRight data-icon="inline-end" />
            </Button>
            <UserMenu
              email={email}
              onSignOut={() => {
                setSigningOut(true);
                void reportFailure("You are still signed in", signOut)
                  .then(() => window.location.assign("/"))
                  .catch(() => setSigningOut(false));
              }}
            />
          </div>
        </div>
      </header>
      <main className="flex-1">
        <div className="mx-auto w-full max-w-5xl px-6 py-10 sm:py-12">
          {signingOut ? <DashboardSkeleton /> : <WaitlistDashboard userEmail={email} />}
        </div>
      </main>
      <Toaster />
    </div>
  );
}

function exportCsv(signups: SignupRow[]) {
  const blob = new Blob([signupsCsv(signups)], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `waitlist-${new Date().toISOString().slice(0, 10)}.csv`;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
  toast.success("CSV downloaded", {
    description: `${signups.length.toLocaleString("en-US")} signups in ${link.download}`,
  });
}
