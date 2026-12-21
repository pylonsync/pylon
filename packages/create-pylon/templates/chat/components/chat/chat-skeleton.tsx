import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";

/**
 * The chat's shape while the session and the data load. With a `message` it
 * shows the message, and a retry button when `onRetry` is set.
 */
export function ChatSkeleton({ message, onRetry }: { message?: string | null; onRetry?: () => void }) {
  return (
    <div className="flex h-dvh overflow-hidden bg-background" aria-busy="true">
      <div className="hidden w-64 shrink-0 flex-col gap-3 bg-sidebar p-4 md:flex">
        <Skeleton className="mb-4 h-7 w-32 bg-sidebar-accent" />
        <Skeleton className="h-4 w-20 bg-sidebar-accent/70" />
        <Skeleton className="h-4 w-28 bg-sidebar-accent/70" />
        <Skeleton className="h-4 w-24 bg-sidebar-accent/70" />
      </div>
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="h-14 shrink-0 border-b border-border/70" />
        <div className="flex w-full max-w-4xl flex-1 flex-col justify-end gap-5 px-6 pb-6">
          {message ? (
            <div className="flex flex-col items-center gap-3 text-center text-[14px] text-muted-foreground">
              <p>{message}</p>
              {onRetry ? <Button onClick={onRetry}>Try again</Button> : null}
            </div>
          ) : (
            ["w-[72%]", "w-[48%]", "w-[64%]"].map((width) => (
              <div key={width} className="flex gap-3">
                <Skeleton className="size-9 rounded-full" />
                <div className="flex-1 space-y-2 pt-1">
                  <Skeleton className="h-3 w-28" />
                  <Skeleton className={`h-3 ${width}`} />
                </div>
              </div>
            ))
          )}
        </div>
        <div className="w-full max-w-4xl px-3 pb-8 sm:px-5">
          <div className="h-12 rounded-2xl bg-card shadow-composer" />
        </div>
      </div>
    </div>
  );
}
