import { useRef } from "react";

/**
 * Keys seen on the first settled render. A key that is not in that set
 * arrived live, so its row gets the rise-and-flash animation. Pass
 * `settled = false` while the live query still loads.
 */
export function useArrivals(keys: string[], settled = true): (key: string) => boolean {
  const seen = useRef<Set<string> | null>(null);
  if (seen.current === null && settled) seen.current = new Set(keys);
  return (key) => seen.current !== null && !seen.current.has(key);
}
