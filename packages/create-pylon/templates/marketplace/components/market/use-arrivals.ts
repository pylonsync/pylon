import { useRef } from "react";

/**
 * Keys seen on the first settled render. A key that is not in that set
 * arrived live, so its row gets the rise-and-flash animation. Pass
 * `settled = false` while the live query still loads.
 *
 * Pass `createdAt` for a list that loads more rows on request: a row created
 * before the newest row of the first render came from a later page, so it
 * does not count as an arrival.
 */
export function useArrivals(
  keys: string[],
  settled = true,
  createdAt?: (key: string) => string | undefined,
): (key: string) => boolean {
  const seen = useRef<Set<string> | null>(null);
  const newest = useRef("");
  if (seen.current === null && settled) {
    seen.current = new Set(keys);
    if (createdAt) newest.current = keys.reduce((max, key) => ((createdAt(key) ?? "") > max ? (createdAt(key) ?? "") : max), "");
  }
  return (key) => {
    if (seen.current === null || seen.current.has(key)) return false;
    const at = createdAt?.(key);
    return at === undefined || at > newest.current;
  };
}
