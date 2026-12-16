import { Skeleton } from "@/components/ui/skeleton";
import { TASK_STATUSES } from "@/lib/work";

/**
 * The board's shape while the replica loads. Showing the real columns keeps
 * the wait from reading as "this project has no tasks", and nothing jumps when
 * the data arrives.
 */
export function BoardSkeleton() {
  return (
    <div className="flex h-full gap-3 overflow-hidden p-4 md:px-5" aria-hidden="true">
      {TASK_STATUSES.map((status, column) => (
        <section
          key={status.id}
          className="flex w-[84vw] shrink-0 flex-col rounded-xl border border-border/70 bg-surface-1 md:w-auto md:max-w-[360px] md:min-w-[220px] md:flex-1"
        >
          <header className="flex items-center gap-2 px-3 py-2.5">
            <span className="text-xs font-medium text-muted-foreground">{status.label}</span>
          </header>
          <div className="flex flex-col gap-2 px-2 pb-2">
            {Array.from({ length: Math.max(1, 3 - column) }).map((_, card) => (
              <div key={card} className="rounded-lg border bg-card p-2.5">
                <Skeleton className="h-3 w-3/4" />
                <Skeleton className="mt-3 size-4 rounded-full" />
              </div>
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}
