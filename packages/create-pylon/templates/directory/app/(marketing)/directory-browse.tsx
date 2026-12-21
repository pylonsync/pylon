"use client";

import { useEffect, useMemo, useState } from "react";
import { db, callFn } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { Toaster } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { siteConfig } from "@/lib/site.config";
import type { ListingRow } from "@/lib/directory";
import {
  ALL_CATEGORIES,
  CategoryTabs,
  SearchBox,
  SortToggle,
  type SortKey,
} from "@/components/directory/browse-controls";
import { BrowseSkeleton } from "@/components/directory/listing-skeleton";
import { ListingList } from "@/components/directory/listing-list";
import { useLocalVotes } from "@/components/directory/use-local-votes";
import { useResultsFor } from "@/components/directory/use-results-for";

// The browse island: search box, category tabs, sort, and the list.
// `db.useSearch("Listing", …)` is a LIVE faceted full-text search: it re-runs
// when the box changes AND whenever the Listing table is written, so vote
// counts change in every open tab when anyone upvotes (the `upvote` mutation
// is the write). No search service, no polling.
//
// Wrapped in <EnsureGuest> so the sync connection (which makes useSearch live)
// is open for anonymous visitors, and so seedListings can run on first load.
// The guest session holds no PII; Listings carry none.

const SORT_FIELDS: Record<SortKey, [string, "asc" | "desc"]> = {
  votes: ["votes", "desc"],
  newest: ["createdAt", "desc"],
};

export function DirectoryBrowse() {
  return (
    <EnsureGuest fallback={<BrowseSkeleton />}>
      <BrowseInner />
    </EnsureGuest>
  );
}

const sendVote = (id: string) => reportFailure("The vote did not count", () => callFn("upvote", { listingId: id }));

type CategoryCounts = { counts: Record<string, number>; total: number };

/** The browse list. Exported for tests; the page renders DirectoryBrowse. */
export function BrowseInner() {
  const [query, setQuery] = useState("");
  const [debounced, setDebounced] = useState("");
  const [category, setCategory] = useState(ALL_CATEGORIES);
  const [sort, setSort] = useState<SortKey>("votes");
  const votes = useLocalVotes(sendVote);
  // The count on every category tab. With no category chosen, the main search
  // gives them. With a category chosen, EveryCategoryCounts runs a second
  // search with no category filter.
  const [tabCounts, setTabCounts] = useState<CategoryCounts>({ counts: {}, total: 0 });
  const filteredByCategory = category !== ALL_CATEGORIES;

  // Seed the directory from config on first visit (idempotent on the server).
  useEffect(() => {
    // A visitor has no use for this error, so it goes to the console.
    callFn("seedListings", {}).catch((error) => console.error("The listings did not load.", error));
  }, []);

  // Wait for a pause in typing before the search runs.
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(query.trim()), 180);
    return () => clearTimeout(timer);
  }, [query]);

  const search = db.useSearch<ListingRow>("Listing", {
    query: debounced,
    filters: filteredByCategory ? { category } : {},
    facets: ["category"],
    sort: SORT_FIELDS[sort],
    pageSize: 100,
  });

  // Take the counts only from this search's own results. Right after a switch
  // back to All, the hook still holds the last category's results.
  const current = useResultsFor(`${debounced}\n${category}\n${sort}`, search.loading);
  useEffect(() => {
    if (filteredByCategory || !current || search.error) return;
    setTabCounts({ counts: search.facetCounts.category ?? {}, total: search.total });
  }, [filteredByCategory, current, search.error, search.facetCounts, search.total]);

  const counts = tabCounts.counts;
  const categories = useMemo(() => {
    const live = Object.keys(counts).sort((a, b) => counts[b] - counts[a]);
    // Keep the chosen tab while a search leaves it with no results.
    return category !== ALL_CATEGORIES && !live.includes(category) ? [...live, category] : live;
  }, [counts, category]);

  return (
    <div className="flex flex-col gap-4">
      <SearchBox value={query} placeholder={siteConfig.intro.searchPlaceholder} onChange={setQuery} />
      <div className="border-b">
        <CategoryTabs
          categories={categories}
          counts={counts}
          total={tabCounts.total}
          value={category}
          onChange={setCategory}
        />
      </div>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="font-mono text-xs text-muted-foreground" aria-live="polite">
          {search.total} {search.total === 1 ? "tool" : "tools"}
          {category !== ALL_CATEGORIES ? ` in ${category}` : ""}
          {debounced ? ` for "${debounced}"` : ""}
        </p>
        <SortToggle value={sort} onChange={setSort} />
      </div>
      <ListingList
        listings={search.hits}
        loading={search.loading}
        filtered={Boolean(debounced) || category !== ALL_CATEGORIES}
        isVoted={votes.has}
        onVote={(id) => void votes.vote(id)}
        onClearFilters={() => {
          setQuery("");
          setCategory(ALL_CATEGORIES);
        }}
      />
      {filteredByCategory ? <EveryCategoryCounts query={debounced} onCounts={setTabCounts} /> : null}
      <Toaster />
    </div>
  );
}

/**
 * Facet counts follow the filters, so while one category is chosen this
 * search, with no category filter, gives the count of every tab.
 */
function EveryCategoryCounts({ query, onCounts }: { query: string; onCounts: (counts: CategoryCounts) => void }) {
  const search = db.useSearch<ListingRow>("Listing", { query, filters: {}, facets: ["category"], pageSize: 1 });
  const current = useResultsFor(query, search.loading);
  useEffect(() => {
    if (!current || search.error) return;
    onCounts({ counts: search.facetCounts.category ?? {}, total: search.total });
  }, [current, search.error, search.facetCounts, search.total, onCounts]);
  return null;
}
