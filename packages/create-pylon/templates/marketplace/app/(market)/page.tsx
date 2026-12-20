import { Suspense, use } from "react";
import { Link, type Metadata, type PageProps, type ServerData } from "@pylonsync/react";
import { PackageSearch } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { EmptyState } from "@/components/empty-state";
import { CategoryLinks, SortLinks, type SortFilter } from "@/components/market/browse-filters";
import { FilterDrawer } from "@/components/market/filter-drawer";
import { SearchForm } from "@/components/market/search-form";
import { ActivityRail, ActivityStrip } from "../../client/ActivityFeed";
import { LiveGrid } from "../../client/LiveGrid";
import { SeedOnEmpty } from "../../client/SeedOnEmpty";
import type { Listing, Offer } from "../../client/market";
import {
  CATEGORIES,
  SORTS,
  browseHref,
  browseListings,
  categoryLabel,
  isCategory,
  type CategoryFilter,
} from "../../lib/catalog";

export const metadata: Metadata = {
  title: "Reprise | Pre-owned furniture, audio, cameras, and clothing",
  description:
    "Buy and sell pre-owned furniture, lighting, audio, cameras, watches, and clothing from independent sellers. Make offers and see them answered live.",
};

function Catalog({
  serverData,
  category,
  query,
  sort,
}: {
  serverData: ServerData;
  category: string;
  query: string;
  sort: string;
}) {
  // Both reads start before the first `use` suspends, so they run at once.
  const activeQuery = serverData.query<Listing>("Listing", { status: "active" });
  const pendingQuery = serverData.query<Offer>("Offer", { status: "pending" });
  // When the first read fails, React stops before it uses the second. This
  // handler keeps a failure of the second read from going unhandled. The
  // read itself is unchanged, so `use` still reports that failure. It uses
  // `then`, because in the browser a read is a settled thenable with no
  // `catch` method.
  pendingQuery.then(undefined, () => {});
  const active = use(activeQuery);
  const pending = use(pendingQuery);

  const matches = browseListings(active, { category, query, sort });
  const inQuery = query ? browseListings(active, { query }) : active;
  const countFor = (id: string) => (id === "all" ? inQuery.length : inQuery.filter((l) => l.category === id).length);
  const sellers = new Set(active.map((l) => l.sellerName)).size;

  const categories: CategoryFilter[] = [{ id: "all", label: "All" }, ...CATEGORIES]
    .map((c) => ({
      id: c.id,
      label: c.label,
      count: countFor(c.id),
      href: browseHref(c.id, query, sort),
      current: category === c.id,
    }))
    .filter((c) => c.id === "all" || c.count > 0 || c.current);
  const sorts: SortFilter[] = SORTS.map((s) => ({
    id: s.id,
    label: s.label,
    href: browseHref(category, query, s.id),
    current: sort === s.id,
  }));

  const heading = query ? `Results for “${query}”` : category !== "all" ? categoryLabel(category) : "Fresh listings";

  return (
    <>
      <div className="flex flex-col gap-4 pt-6 pb-5 sm:pt-8 lg:flex-row lg:items-end lg:justify-between">
        <div className="min-w-0">
          <h1 className="font-display text-[40px] leading-[1.02] tracking-[-0.01em] sm:text-[52px]">{heading}</h1>
          <p className="mt-2 text-sm text-muted-foreground">
            {matches.length} {matches.length === 1 ? "item" : "items"} for sale
            {category === "all" && !query
              ? ` from ${sellers} independent ${sellers === 1 ? "seller" : "sellers"}`
              : ""}
            . Offers and sold status update live.
          </p>
        </div>
        <div className="hidden md:block">
          <SortLinks sorts={sorts} />
        </div>
      </div>

      <div className="hidden md:block">
        <CategoryLinks categories={categories} />
      </div>
      <div className="md:hidden">
        <FilterDrawer categories={categories} sorts={sorts} />
      </div>

      <div className="pt-4 xl:hidden">
        <ActivityStrip />
      </div>

      <div className="grid gap-8 pt-6 xl:grid-cols-[minmax(0,1fr)_320px]">
        <section aria-label="Listings" className="min-w-0">
          {active.length === 0 ? (
            <EmptyState
              icon={<PackageSearch />}
              title="Adding sample listings"
              description="The catalog shows in a moment."
              className="min-h-80 rounded-2xl border"
              action={<SeedOnEmpty count={active.length} />}
            />
          ) : matches.length === 0 ? (
            <EmptyState
              icon={<PackageSearch />}
              title="No listing matches"
              description="Try another category or a broader search."
              className="min-h-80 rounded-2xl border"
              action={<Button render={<Link href="/" />}>Clear filters</Button>}
            />
          ) : (
            <LiveGrid initial={active} initialOffers={pending} category={category} query={query} sort={sort} />
          )}
        </section>
        <aside className="hidden xl:block">
          <div className="sticky top-20">
            <ActivityRail />
          </div>
        </aside>
      </div>
    </>
  );
}

function CatalogSkeleton() {
  return (
    <div className="pt-8">
      <Skeleton className="h-12 w-72" />
      <Skeleton className="mt-3 h-4 w-96 max-w-full" />
      <div className="mt-8 grid grid-cols-2 gap-x-4 gap-y-8 md:grid-cols-3 xl:grid-cols-4">
        {Array.from({ length: 8 }).map((_, index) => (
          <div key={index}>
            <Skeleton className="aspect-[4/5] rounded-xl" />
            <Skeleton className="mt-3 h-4 w-1/3" />
            <Skeleton className="mt-2 h-3.5 w-3/4" />
          </div>
        ))}
      </div>
    </div>
  );
}

export default function BrowsePage({ searchParams, serverData }: PageProps) {
  const category =
    typeof searchParams.category === "string" && isCategory(searchParams.category) ? searchParams.category : "all";
  const query = typeof searchParams.q === "string" ? searchParams.q.trim() : "";
  const sort = typeof searchParams.sort === "string" ? searchParams.sort : "latest";

  return (
    <>
      <SearchForm id="mobile-search" defaultValue={query} placeholder="Search listings" className="pt-4 md:hidden" />
      <Suspense fallback={<CatalogSkeleton />}>
        <Catalog serverData={serverData} category={category} query={query} sort={sort} />
      </Suspense>
    </>
  );
}
