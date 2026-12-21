import { useCallback, useRef } from "react";

/**
 * A function with the same identity on every render that calls the latest
 * `fn`. Pass it to a memoized child, so the child does not re-render when
 * only the parent's state changed.
 */
export function useStableCallback<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
  const ref = useRef(fn);
  ref.current = fn;
  return useCallback((...args: A) => ref.current(...args), []);
}
