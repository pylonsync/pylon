"use client";

import { useCallback, useEffect, useState } from "react";

const PREFIX = "voted:";

function storedVotes(): Set<string> {
  try {
    return new Set(
      Object.keys(localStorage)
        .filter((key) => key.startsWith(PREFIX))
        .map((key) => key.slice(PREFIX.length)),
    );
  } catch {
    // Storage is off (private mode): votes are not remembered.
    return new Set();
  }
}

function isStored(id: string): boolean {
  try {
    return localStorage.getItem(`${PREFIX}${id}`) !== null;
  } catch {
    return false;
  }
}

/**
 * Votes this browser has cast. localStorage keeps them, so the arrow stays
 * pressed after a reload, and a vote in another tab shows here at once.
 * `vote` reads storage again before it sends, so two tabs cannot vote twice.
 * The count itself comes from the live search.
 */
export function useLocalVotes(send: (id: string) => Promise<unknown>) {
  const [voted, setVoted] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    setVoted(storedVotes());
    // The browser sends `storage` events only to the other tabs.
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key.startsWith(PREFIX)) setVoted(storedVotes());
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const mark = useCallback((id: string, on: boolean) => {
    setVoted((prev) => {
      const next = new Set(prev);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
    try {
      if (on) localStorage.setItem(`${PREFIX}${id}`, "1");
      else localStorage.removeItem(`${PREFIX}${id}`);
    } catch {
      // Storage is off: the vote still counts on the server.
    }
  }, []);

  const vote = useCallback(
    async (id: string) => {
      if (voted.has(id)) return;
      if (isStored(id)) {
        // Another tab voted for this listing.
        setVoted((prev) => new Set(prev).add(id));
        return;
      }
      mark(id, true);
      try {
        await send(id);
      } catch {
        mark(id, false);
      }
    },
    [voted, mark, send],
  );

  return { has: (id: string) => voted.has(id), vote };
}
