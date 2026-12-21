import type { ReactNode } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import { FEATURED_CELL, FEATURED_PHOTO } from "./product-card";

/**
 * The product grid. The first product is featured: two columns wide on a
 * tablet, and two columns by two rows on a desktop, beside a 2x2 block of the rest.
 */
export function ProductGrid({ children }: { children: ReactNode }) {
  return <div className="grid gap-x-6 gap-y-14 sm:grid-cols-2 lg:grid-cols-4 lg:gap-x-8">{children}</div>;
}

export function ProductGridSkeleton() {
  return (
    <ProductGrid>
      {Array.from({ length: 5 }).map((_, i) => (
        <div key={i} className={cn("flex flex-col", i === 0 && FEATURED_CELL)}>
          <Skeleton className={cn("rounded-none bg-stone", i === 0 ? FEATURED_PHOTO : "aspect-[4/5]")} />
          <div className="mt-5 flex justify-between">
            <Skeleton className="h-6 w-1/2" />
            <Skeleton className="h-5 w-12" />
          </div>
          <Skeleton className="mt-3 h-4 w-3/4" />
          <div className="mt-6 flex justify-between">
            <Skeleton className="h-4 w-20" />
            <Skeleton className="h-10 w-32 rounded-full" />
          </div>
        </div>
      ))}
    </ProductGrid>
  );
}
