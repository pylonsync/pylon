import React, { createContext, useContext, useEffect, useState } from "react";
import { db } from "@pylonsync/react";

type RowsHook = <T extends { orgId: string }>(entity: string, initial: T[], orgId: string) => T[];

/**
 * Rows of `entity` for one workspace, live. The server render and the first
 * client paint use `initial` (resolved with `serverData` in the page), so the
 * HTML and the hydrated tree match and nothing flashes empty. After mount the
 * list switches to the synced replica, which updates on every write from any
 * tab or teammate.
 *
 * The entity's read policy already limits the replica to the active
 * workspace; the `orgId` filter drops rows from a previous workspace that
 * can linger for a moment after switching.
 */
function useSyncedRows<T extends { orgId: string }>(entity: string, initial: T[], orgId: string): T[] {
  const [hydrated, setHydrated] = useState(false);
  useEffect(() => setHydrated(true), []);
  const { data, loading } = db.useQuery<T>(entity);
  if (!hydrated || loading) return initial;
  return data.filter((row) => row.orgId === orgId);
}

/** The rows it was given, with no query: the fixture preview. */
function useFixedRows<T extends { orgId: string }>(_entity: string, initial: T[]): T[] {
  return initial;
}

// The hook that useLiveRows runs comes from context. A tree inside
// <StaticRows> gets useFixedRows, so it never opens a live query; every other
// tree gets useSyncedRows. The provider wraps a whole tree and never changes,
// so a component always calls the same hooks.
const RowsHookContext = createContext<RowsHook>(useSyncedRows);
const PreviewContext = createContext(false);

/**
 * Renders `children` from fixtures: useLiveRows returns the rows it was given
 * and opens no query, and usePreview() returns true so components skip
 * server reads and session controls. `/internal/stress` uses it to render the
 * dashboard without touching the signed-in session.
 */
export function StaticRows({ children }: { children: React.ReactNode }) {
  return React.createElement(
    RowsHookContext.Provider,
    { value: useFixedRows },
    React.createElement(PreviewContext.Provider, { value: true }, children),
  );
}

/** True inside <StaticRows>: the tree renders fixtures, not the live session. */
export function usePreview(): boolean {
  return useContext(PreviewContext);
}

/** Rows of `entity` for one workspace: live, or fixtures inside <StaticRows>. */
export function useLiveRows<T extends { orgId: string }>(
  entity: string,
  initial: T[],
  orgId: string,
): T[] {
  const useRows = useContext(RowsHookContext);
  return useRows(entity, initial, orgId);
}
