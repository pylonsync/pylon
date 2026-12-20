"use client";

import { useEffect, useRef, useState } from "react";
import { callFn } from "@pylonsync/react";
import { listingIdBatches, type MarketCounts } from "@/lib/market-counts";

/**
 * The dashboard counts from myMarketCounts, loaded again when `version` or
 * `listingIds` changes. Null while the counts are unknown: before the first
 * answer, and after a load in which every call failed.
 *
 * One load runs at a time. A change during a load starts one more load when
 * it ends, so a slow server still shows its answers while changes continue.
 * The listing ids go out in calls of at most 100. When some calls fail, the
 * calls that succeeded are used, and the failed listings keep their last
 * pending counts.
 */
export function useMarketCounts(listingIds: string[], version: number): MarketCounts | null {
  const [counts, setCounts] = useState<MarketCounts | null>(null);
  const key = listingIds.join(",");
  const latestKey = useRef(key);
  latestKey.current = key;
  const running = useRef(false);
  const again = useRef(false);
  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  useEffect(() => {
    if (running.current) {
      again.current = true;
      return;
    }
    const load = async () => {
      running.current = true;
      try {
        do {
          again.current = false;
          const ids = latestKey.current ? latestKey.current.split(",") : [];
          const batches = listingIdBatches(ids);
          const answers = await Promise.allSettled(
            batches.map((batch) => callFn<MarketCounts>("myMarketCounts", { listingIds: batch })),
          );
          if (!alive.current) return;
          const done = answers.flatMap((a) => (a.status === "fulfilled" ? [a.value] : []));
          const failed = answers.flatMap((a) => (a.status === "rejected" ? [a.reason] : []));
          for (const reason of failed) console.warn("myMarketCounts failed", reason);
          if (done.length === 0) {
            setCounts(null);
            continue;
          }
          setCounts((prev) => {
            const pendingByListing: Record<string, number> = {};
            answers.forEach((answer, i) => {
              for (const id of batches[i]) {
                const value =
                  answer.status === "fulfilled" ? answer.value.pendingByListing[id] : prev?.pendingByListing[id];
                if (value !== undefined) pendingByListing[id] = value;
              }
            });
            return { ...done[0], pendingByListing };
          });
        } while (again.current && alive.current);
      } finally {
        running.current = false;
      }
    };
    void load();
  }, [version, key]);

  return counts;
}
