"use client";

import { useEffect, useRef, useState } from "react";
import { callFn } from "@pylonsync/react";
import { isMarketCounts, listingIdBatches, type MarketCounts } from "@/lib/market-counts";

/**
 * The dashboard counts from myMarketCounts for the account `userId`, loaded
 * again when `version` or `listingIds` changes. Null while the counts are
 * unknown: before the first answer, after a load in which every call failed,
 * and from an account change until the new account's first answer.
 *
 * One load runs at a time. A change during a load starts one more load when
 * it ends, so a slow server still shows its answers while changes continue.
 * An answer for an account that is no longer signed in is dropped. The
 * listing ids go out in calls of at most 100. A call that throws or answers
 * with something that is not a count is a failed call. When some calls fail,
 * the calls that succeeded are used, and the failed listings keep their last
 * pending counts.
 */
export function useMarketCounts(listingIds: string[], version: number, userId: string): MarketCounts | null {
  const [counts, setCounts] = useState<MarketCounts | null>(null);
  const key = listingIds.join(",");
  const latestKey = useRef(key);
  latestKey.current = key;
  const latestUser = useRef(userId);
  latestUser.current = userId;
  const running = useRef(false);
  const again = useRef(false);
  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  // Another account's counts are not shown, not even for one render.
  const [shownUser, setShownUser] = useState(userId);
  if (shownUser !== userId) {
    setShownUser(userId);
    setCounts(null);
  }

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
          const user = latestUser.current;
          const ids = latestKey.current ? latestKey.current.split(",") : [];
          const batches = listingIdBatches(ids);
          const settled = await Promise.allSettled(
            batches.map((batch) => callFn<unknown>("myMarketCounts", { listingIds: batch })),
          );
          if (!alive.current) return;
          // The account changed during the load. Its answer is not this account's.
          if (user !== latestUser.current) {
            again.current = true;
            continue;
          }
          const answers = settled.map((a, i) =>
            a.status === "fulfilled" && isMarketCounts(a.value, batches[i]) ? a.value : null,
          );
          settled.forEach((a, i) => {
            if (answers[i] === null) console.warn("myMarketCounts failed", a.status === "rejected" ? a.reason : a.value);
          });
          const first = answers.find((a): a is MarketCounts => a !== null);
          if (!first) {
            setCounts(null);
            continue;
          }
          setCounts((prev) => {
            const pendingByListing: Record<string, number> = {};
            answers.forEach((answer, i) => {
              for (const id of batches[i]) {
                const value = answer ? answer.pendingByListing[id] : prev?.pendingByListing[id];
                if (value !== undefined) pendingByListing[id] = value;
              }
            });
            return { ...first, pendingByListing };
          });
        } while (again.current && alive.current);
      } finally {
        running.current = false;
      }
    };
    void load();
  }, [version, key, userId]);

  return counts;
}
