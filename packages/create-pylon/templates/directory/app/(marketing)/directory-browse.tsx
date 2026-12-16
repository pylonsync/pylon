"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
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

function BrowseInner() {
  const [query, setQuery] = useState("");
  const [debounced, setDebounced] = useState("");
  const [category, setCategory] = useState(ALL_CATEGORIES);
  const [sort, setSort] = useState<SortKey>("votes");
  const votes = useLocalVotes();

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
    filters: category === ALL_CATEGORIES ? {} : { category },
    facets: ["category"],
    sort: SORT_FIELDS[sort],
    pageSize: 100,
  });

  // Facet counts follow the filters, so a second search with no category
  // filter gives the count of every tab while one category is chosen.
  const everyCategory = db.useSearch<ListingRow>("Listing", {
    query: debounced,
    filters: {},
    facets: ["category"],
    pageSize: 1,
  });

  const counts = everyCategory.facetCounts.category ?? {};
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
          total={everyCategory.total}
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
      <Toaster />
    </div>
  );
}

// Votes this browser has cast. localStorage keeps them, so the arrow stays
// pressed after a reload. The count itself comes from the live search.
function useLocalVotes() {
  const [voted, setVoted] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    try {
      const ids = Object.keys(localStorage)
        .filter((key) => key.startsWith("voted:"))
        .map((key) => key.slice("voted:".length));
      setVoted(new Set(ids));
    } catch {
      // Storage is off (private mode): votes are not remembered.
    }
  }, []);

  const mark = useCallback((id: string, on: boolean) => {
    setVoted((prev) => {
      const next = new Set(prev);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
    try {
      if (on) localStorage.setItem(`voted:${id}`, "1");
      else localStorage.removeItem(`voted:${id}`);
    } catch {
      // Storage is off: the vote still counts on the server.
    }
  }, []);

  const vote = useCallback(
    async (id: string) => {
      if (voted.has(id)) return;
      mark(id, true);
      try {
        await reportFailure("The vote did not count", () => callFn("upvote", { listingId: id }));
      } catch {
        mark(id, false);
      }
    },
    [voted, mark],
  );

  return { has: (id: string) => voted.has(id), vote };
}
