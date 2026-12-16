"use client";

import { useEffect, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { CircleAlert } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Toaster, toast } from "@/components/ui/toast";
import { AccountMenu } from "@/components/dashboard/account-menu";
import { DashboardSkeleton } from "@/components/dashboard/dashboard-skeleton";
import { OwnerOnly } from "@/components/dashboard/owner-only";
import { StatCards } from "@/components/dashboard/stat-cards";
import { SubscriberTable } from "@/components/dashboard/subscriber-table";
import { TrendChart } from "@/components/dashboard/trend-chart";
import { subscribersCsv } from "@/lib/format";
import type { SubscriberRow, SubscriberStatsData, SubscriberStatsResult } from "@/lib/stats";
import { reportFailure } from "@/lib/report-failure";
import { callOptional } from "@/lib/optional-call";

// The owner's live dashboard. Liveness rides the same public aggregate the
// landing page uses: `db.useQuery("SubscriberCount")` re-renders when the
// count changes (in every tab, through the replica). The emails never sync.
// They come from the owner-gated `subscriberStats` function, fetched on mount
// and again when the live count changes, so PII only travels through that
// call.
export function SubscriberDashboard({ userEmail }: { userEmail: string }) {
  const { data: statRows } = db.useQuery<{ id: string; count: number }>("SubscriberCount");
  const liveCount = statRows.length > 0 ? statRows[0].count : 0;

  const [data, setData] = useState<SubscriberStatsData | null>(null);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // In `pylon dev` an empty list gets demo subscribers (functions/seedDemo.ts).
  // On a deploy the call returns without writing.
  useEffect(() => {
    void reportFailure("The demo data did not load", () => callOptional(() => callFn("seedDemo", {}))).catch(() => {});
  }, []);

  useEffect(() => {
    let cancelled = false;
    callFn<SubscriberStatsResult>("subscriberStats", {})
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
    // Fetch again when a new subscriber changes the live count.
  }, [liveCount]);

  let body;
  if (denied) {
    body = <OwnerOnly email={userEmail} />;
  } else if (error) {
    body = (
      <Alert variant="destructive">
        <CircleAlert />
        <AlertTitle>The subscribers did not load</AlertTitle>
        <AlertDescription>{error}</AlertDescription>
      </Alert>
    );
  } else if (!data) {
    body = <DashboardSkeleton />;
  } else {
    body = (
      <div className="flex flex-col gap-6">
        <StatCards
          stats={[
            { label: "Subscribers", value: data.total },
            { label: "Last 7 days", value: data.last7 },
            { label: "Today", value: data.today },
          ]}
        />
        <TrendChart daily={data.daily} />
        <SubscriberTable
          subscribers={data.subscribers}
          onExport={() => {
            downloadCsv(data.subscribers);
            toast("The CSV file is downloaded", {
              description: `${data.subscribers.length.toLocaleString("en-US")} subscribers`,
            });
          }}
        />
      </div>
    );
  }

  return (
    <>
      <div className="flex flex-col gap-2 pb-8 sm:flex-row sm:items-end sm:justify-between">
        <div>
          <h1 className="text-[2.25rem] leading-none font-medium text-ink">Subscribers</h1>
          <p className="mt-3 text-base text-ink-2">
            New subscribers show here when they sign up. Your site shows the same total.
          </p>
        </div>
        <p className="flex items-center gap-2 text-sm text-ink-2">
          <span className="relative flex size-2">
            <span className="absolute inline-flex size-2 animate-ping rounded-full bg-brand/60" />
            <span className="relative inline-flex size-2 rounded-full bg-brand" />
          </span>
          Live
        </p>
      </div>
      <div className="font-sans">{body}</div>
      <Toaster />
    </>
  );
}

function downloadCsv(subscribers: SubscriberRow[]) {
  const blob = new Blob([subscribersCsv(subscribers)], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `subscribers-${new Date().toISOString().slice(0, 10)}.csv`;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}

/** The account menu in the dashboard header. Sign out goes to the home page. */
export function DashboardAccount({ email }: { email: string }) {
  const { signOut } = useAuth();
  return (
    <AccountMenu
      email={email}
      onSignOut={() =>
        void reportFailure("You are still signed in", async () => {
          await signOut();
          window.location.assign("/");
        }).catch(() => {})
      }
    />
  );
}
