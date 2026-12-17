"use client";

import { useState } from "react";

/**
 * True when a search's results belong to `key`, its current request.
 *
 * After its spec changes, `db.useSearch` still returns the previous results,
 * with `loading` false, until its effect starts the new request. So the
 * results count as current only after `loading` goes true and then false
 * again for this key.
 *
 * While a later request for the same key runs (a live refresh, or a retry
 * after an error), the hook can still hold another key's results, so they
 * do not count as current until that request ends.
 */
export function useResultsFor(key: string, loading: boolean): boolean {
  const [state, setState] = useState({ key, started: loading, settled: false });
  let next = state;
  if (next.key !== key) next = { key, started: loading, settled: false };
  if (!next.settled && loading && !next.started) next = { ...next, started: true };
  if (!next.settled && next.started && !loading) next = { ...next, settled: true };
  if (next !== state) setState(next);
  return next.settled && !loading;
}
