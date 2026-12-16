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
  // Each load takes a number. An answer for an older number is dropped, so a
  // slow answer for the last tab cannot replace the open tab's rows.
  const generation = useRef(0);
  const loaded = useRef(0);
  const fetchRef = useRef(fetchPage);
  fetchRef.current = fetchPage;

  const fail = (err: unknown) => setError(err instanceof Error ? err.message : String(err));

  const refresh = useCallback(async () => {
    const mine = ++generation.current;
    const target = Math.max(firstPage, loaded.current);
    try {
      const all: T[] = [];
      let cursor: PageCursor | null = null;
      // Stop when the server says no row is left, when an answer is empty,
      // or when the list is as long as before. A short page does not stop it.
      do {
        const answer = await fetchRef.current(cursor);
        if (mine !== generation.current) return;
        if (!answer.authorized) {
          setDenied(true);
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
    } catch (err) {
      if (mine === generation.current) fail(err);
    }
  }, [firstPage]);

  useEffect(() => {
    loaded.current = 0;
    setRows(null);
    setNext(null);
    void refresh();
  }, [listKey, refresh]);

  const showMore = useCallback(() => {
    if (!next || loadingMore) return;
    const mine = generation.current;
    setLoadingMore(true);
    void fetchRef
      .current(next)
      .then((answer) => {
        if (mine !== generation.current) return;
        if (!answer.authorized) {
          setDenied(true);
          return;
        }
        setRows((prev) => {
          const seen = new Set((prev ?? []).map((r) => r.id));
          const merged = [...(prev ?? []), ...answer.rows.filter((r) => !seen.has(r.id))];
          loaded.current = merged.length;
          return merged;
        });
        setNext(answer.rows.length === 0 ? null : answer.next);
      })
      .catch(fail)
      .finally(() => setLoadingMore(false));
  }, [next, loadingMore]);

  return { rows, hasMore: next !== null, loadingMore, denied, error, showMore, refresh };
}
