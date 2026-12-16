import { Skeleton } from "@/components/ui/skeleton";

/** Placeholder rows in the shape of the listing list, while the search loads. */
export function ListingSkeleton({ rows = 6 }: { rows?: number }) {
  return (
    <ul aria-hidden="true">
      {Array.from({ length: rows }, (_, index) => (
        <li
          key={index}
          className="grid grid-cols-[auto_auto_minmax(0,1fr)] items-start gap-3 border-b py-3"
        >
          <Skeleton className="h-11 w-11" />
          <Skeleton className="size-10" />
          <div className="flex flex-col gap-2 py-0.5">
            <Skeleton className="h-3.5 w-1/3" />
            <Skeleton className="h-3 w-2/3" />
          </div>
        </li>
      ))}
    </ul>
  );
}

/** The whole browse area before the guest session is ready. */
export function BrowseSkeleton() {
  return (
    <div className="flex flex-col gap-4" aria-hidden="true">
      <Skeleton className="h-10 w-full" />
      <Skeleton className="h-8 w-full" />
      <ListingSkeleton />
    </div>
  );
}
