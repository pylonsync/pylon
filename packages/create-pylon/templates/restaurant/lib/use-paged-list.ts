"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import type { PageCursor } from "./key-page";

export type PageAnswer<T> = { authorized: true; rows: T[]; next: PageCursor | null } | { authorized: false };

export interface PagedList<T> {
  /** The loaded rows, or null while the first page loads. */
  rows: T[] | null;
  hasMore: boolean;
  loadingMore: boolean;
  denied: boolean;
  error: string | null;
  showMore: () => void;
  /** Load the list again from the start, as many rows as are loaded now. */
  refresh: () => Promise<void>;
  /**
   * Load the list again unless a load or a "Show more" page runs now. For a
   * timer: a slow load or page finishes instead of starting again on each
   * tick.
   */
  refreshIfIdle: () => Promise<void>;
}

/**
 * A list that loads a page at a time through an owner query. `listKey` names
 * the list (a tab or a day): when it changes, the list starts again from the
 * first page. `refresh` keeps the rows the owner already opened with "Show
 * more", so a live update does not shorten the list.
 */
export function usePagedList<T extends { id: string }>(
  listKey: string,
  fetchPage: (after: PageCursor | null) => Promise<PageAnswer<T>>,
  firstPage: number,
): PagedList<T> {
  const [rows, setRows] = useState<T[] | null>(null);
  const [next, setNext] = useState<PageCursor | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Each load of the list takes a number. An answer for an older number is
  // dropped, so a slow answer for the last tab cannot replace the open tab's
  // rows, and a "Show more" page cannot join a list loaded after it started.
  const generation = useRef(0);
  // The newest refresh, while it runs. An older refresh waits for it.
  const running = useRef<Promise<void> | null>(null);
  // True from a "Show more" click until its rows are in the list. A refresh
  // that starts or runs meanwhile loads that page after it, from its own cursor.
  const moreWanted = useRef(false);
  // The "Show more" page request while it runs, with the load it belongs to.
  // A page for an older load cannot change the list, so it does not count.
  const paging = useRef<{ request: Promise<void>; mine: number } | null>(null);
  const loaded = useRef(0);
  const fetchRef = useRef(fetchPage);
  fetchRef.current = fetchPage;

  const wantMore = (on: boolean) => {
    moreWanted.current = on;
    setLoadingMore(on);
  };

  const fail = (err: unknown) => setError(err instanceof Error ? err.message : String(err));

  const loadMore = useCallback((cursor: PageCursor, mine: number) => {
    const request: Promise<void> = fetchRef
      .current(cursor)
      .then((answer) => {
        // A newer load replaced the list. If it is a refresh, it loads this page again.
        if (mine !== generation.current) return;
        if (!answer.authorized) {
          setDenied(true);
        } else {
          setRows((prev) => {
            const seen = new Set((prev ?? []).map((r) => r.id));
            const merged = [...(prev ?? []), ...answer.rows.filter((r) => !seen.has(r.id))];
            loaded.current = merged.length;
            return merged;
          });
          setNext(answer.rows.length === 0 ? null : answer.next);
        }
        wantMore(false);
      })
      .catch((err) => {
        if (mine !== generation.current) return;
        fail(err);
        wantMore(false);
      })
      .finally(() => {
        if (paging.current?.request === request) paging.current = null;
      });
    paging.current = { request, mine };
  }, []);

  /**
   * Loads the list again. The promise settles when the list shows a load that
   * started after this call: a refresh that a newer one replaces waits for it.
   */
  const refresh = useCallback((): Promise<void> => {
    const mine = ++generation.current;
    const target = Math.max(firstPage, loaded.current);
    const run = (async () => {
      try {
        const all: T[] = [];
        let cursor: PageCursor | null = null;
        // Stop when the server says no row is left, when an answer is empty,
        // or when the list is as long as before. A short page does not stop it.
        do {
          const answer = await fetchRef.current(cursor);
          if (mine !== generation.current) return running.current ?? undefined;
          if (!answer.authorized) {
            setDenied(true);
            wantMore(false);
            return;
          }
          all.push(...answer.rows);
          cursor = answer.next;
          if (answer.rows.length === 0) cursor = null;
        } while (cursor && all.length < target);
        loaded.current = all.length;
        setRows(all);
        setNext(cursor);
        setDenied(false);
        setError(null);
        if (moreWanted.current) {
          if (cursor) loadMore(cursor, mine);
          else wantMore(false);
        }
      } catch (err) {
        if (mine !== generation.current) return running.current ?? undefined;
        fail(err);
        wantMore(false);
      } finally {
        if (mine === generation.current) running.current = null;
      }
    })();
    running.current = run;
    return run;
  }, [firstPage, loadMore]);

  useEffect(() => {
    loaded.current = 0;
    setRows(null);
    setNext(null);
    wantMore(false);
    void refresh();
  }, [listKey, refresh]);

  const showMore = useCallback(() => {
    if (!next || moreWanted.current) return;
    wantMore(true);
    // While a refresh runs, the page loads after it, from the refreshed cursor.
    if (!running.current) loadMore(next, generation.current);
  }, [next, loadMore]);

  const refreshIfIdle = useCallback(
    (): Promise<void> => {
      if (running.current) return running.current;
      if (paging.current && paging.current.mine === generation.current) return paging.current.request;
      return refresh();
    },
    [refresh],
  );

  return { rows, hasMore: next !== null, loadingMore, denied, error, showMore, refresh, refreshIfIdle };
}
