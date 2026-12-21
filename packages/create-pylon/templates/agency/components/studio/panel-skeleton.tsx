import { Skeleton } from "@/components/ui/skeleton";

/** The shape of a back-office page while its data loads. */
export function PanelSkeleton({ stats = true }: { stats?: boolean }) {
  return (
    <div className="flex flex-col gap-6 p-4 md:p-8" aria-hidden="true">
      {stats ? (
        <div className="grid gap-3 sm:grid-cols-3">
          {[0, 1, 2].map((i) => (
            <Skeleton key={i} className="h-24 rounded-xl" />
          ))}
        </div>
      ) : null}
      <Skeleton className="h-8 w-72" />
      <Skeleton className="h-64 rounded-xl" />
    </div>
  );
}
