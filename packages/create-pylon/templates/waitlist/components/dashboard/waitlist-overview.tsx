import { StatCards } from "@/components/dashboard/stat-cards";
import { TrendChart } from "@/components/dashboard/trend-chart";
import { SignupTable } from "@/components/dashboard/signup-table";
import type { WaitlistStatsData } from "@/lib/stats";

/** The owner's view of the waitlist: totals, the 30-day chart and the list. */
export function WaitlistOverview({
  data,
  onExport,
}: {
  data: WaitlistStatsData;
  onExport: () => void;
}) {
  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-col gap-2 sm:flex-row sm:items-end sm:justify-between">
        <div>
          <h1 className="font-display text-[2rem] font-bold leading-none tracking-[-0.02em]">
            Waitlist
          </h1>
          <p className="mt-3 text-sm text-muted-foreground">
            A signup shows here when someone joins. The landing page shows the same total.
          </p>
        </div>
        <p className="flex items-center gap-2 font-mono-ui text-xs text-muted-foreground">
          <span className="relative flex size-2">
            <span className="absolute inline-flex size-2 animate-ping rounded-full bg-primary/60" />
            <span className="relative inline-flex size-2 rounded-full bg-primary" />
          </span>
          live
        </p>
      </div>
      <StatCards total={data.total} last7={data.last7} today={data.today} />
      <TrendChart daily={data.daily} />
      <SignupTable signups={data.signups} onExport={onExport} />
    </div>
  );
}
