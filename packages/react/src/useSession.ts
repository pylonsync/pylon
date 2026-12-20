"use client";

import { SyncEngine, type ResolvedSession } from "@pylonsync/sync";
import type React from "react";
import { createContext, useContext, useEffect, useMemo, useSyncExternalStore } from "react";

export type { ResolvedSession };

export interface UseSessionReturn {
  /** Server-resolved session. `userId=null` means anonymous. */
  session: ResolvedSession;
  /**
   * True once `/api/auth/me` has answered during this engine run, or when
   * the page was server-rendered for a signed-in user: until the engine
   * answers, `session` is then the one the server read from the request's
   * cookie. Otherwise, until the answer, `session` is the empty placeholder:
   * `userId` is null because the answer has not arrived, not because the
   * user is anonymous. Route
   * guards must not send a user to sign-in while this is false. Stays
   * false on an offline start; the persisted token still authenticates
   * the replica and the next successful pull resolves it.
   */
  resolved: boolean;
  /** Convenience accessors. */
  userId: string | null;
  tenantId: string | null;
  isAdmin: boolean;
  isAuthenticated: boolean;
  /**
   * Switch the active tenant. POSTs to /api/auth/select-org, verifies
   * membership server-side, resets the local replica so stale rows
   * from the previous tenant disappear, and refreshes the cached
   * session — all in one await. Throws (with `.code`/`.status`) on
   * NOT_A_MEMBER and other server errors.
   */
  selectOrg: (orgId: string) => Promise<void>;
  /** Drop the active tenant (back to no-org state). */
  clearOrg: () => Promise<void>;
  /** Revoke the current session server-side and refresh. */
  signOut: () => Promise<void>;
  /**
   * Escape hatch — refresh the cached session without mutating it.
   * Most apps shouldn't need this; the helpers above already include
   * a refresh. Useful when app code calls /api/auth/* via its own
   * client and needs the engine to observe the change.
   */
  refresh: () => Promise<void>;
}

/** Shared with the SSR runtime and the client runtime (their
 *  `withServerSession`), which provide the value. */
const SERVER_SESSION_KEY = Symbol.for("@pylonsync/react.serverSession");

interface ServerSession {
  userId: string;
  tenantId: string | null;
  isAdmin: boolean;
  roles: string[];
}

/** The context value: `withServerSession` in @pylonsync/functions. */
interface ServerSessionValue {
  readonly session: ServerSession | null;
}

function serverSessionContext(): React.Context<ServerSessionValue | null> {
  const g = globalThis as Record<symbol, unknown>;
  const existing = g[SERVER_SESSION_KEY] as React.Context<ServerSessionValue | null> | undefined;
  if (existing) return existing;
  const created = createContext<ServerSessionValue | null>(null);
  g[SERVER_SESSION_KEY] = created;
  return created;
}

/** The signed-in session the server rendered this page for, as a
 *  `ResolvedSession`, or null outside a signed-in server-rendered page.
 *  With `enabled` false it is null and the context's `session` is not
 *  read: on the server, a read counts as reading the request's user. */
function useServerSession(enabled: boolean): ResolvedSession | null {
  const context = useContext(serverSessionContext());
  const value = enabled ? (context?.session ?? null) : null;
  const userId = value?.userId ?? null;
  const tenantId = value?.tenantId ?? null;
  const isAdmin = value?.isAdmin === true;
  const rolesKey = JSON.stringify(value?.roles ?? []);
  return useMemo(
    () => (userId ? { userId, tenantId, isAdmin, roles: JSON.parse(rolesKey) as string[] } : null),
    [userId, tenantId, isAdmin, rolesKey],
  );
}

/**
 * Subscribe to the server-resolved session held by the sync engine.
 *
 * The engine fetches `/api/auth/me` on start and on token flips, caches
 * the result, and notifies the store on change — so this hook is
 * purely a reader. The exposed helpers (selectOrg, clearOrg, signOut)
 * combine the server fetch + cache refresh + replica reset into one
 * call so app code doesn't need to remember the manual
 * `notifySessionChanged()` step after every auth mutation.
 */
export function useSession(sync: SyncEngine): UseSessionReturn {
  // Until the engine has its own answer, a signed-in page uses the session
  // the server read from the request. Both the server render and the
  // hydration see it, so they agree, and a signed-in reload paints signed in.
  // Only an engine that uses the page's session gets it: an engine with its
  // own baseUrl or token has its own user (`SyncEngineConfig.pageSession`).
  const serverSession = useServerSession(sync.usesPageSession());
  const session = useSyncExternalStore(
    (cb) => sync.store.subscribe(cb),
    () => (sync.sessionResolved() ? sync.resolvedSession() : serverSession ?? sync.resolvedSession()),
    () => serverSession ?? sync.resolvedSession(),
  );
  const resolved = useSyncExternalStore(
    (cb) => sync.store.subscribe(cb),
    () => sync.sessionResolved() || serverSession != null,
    () => serverSession != null,
  );

  // Watch the localStorage token key. If another tab signs in/out, or the
  // app writes a new token without going through `notifySessionChanged`,
  // our cached session still matches the old identity until the next
  // pull. A `storage` event covers the cross-tab case; a mount-time
  // check covers the same-tab write-then-mount race. The check fetches
  // only when the session is not known for the current token, and joins
  // a request in flight, so a screen of session readers makes one call.
  useEffect(() => {
    void sync.refreshSessionIfStale();
    const onStorage = (e: StorageEvent) => {
      // Only refresh when the key that actually changed looks like a
      // pylon token. Skip unrelated keys so we don't generate an
      // /api/auth/me flood from noisy apps.
      if (!e.key) return;
      if (e.key.startsWith("pylon_") || e.key.startsWith("pylon:")) {
        if (e.key.endsWith("token") || e.key.endsWith(":token")) {
          void sync.notifySessionChanged();
        }
      }
    };
    // React Native defines `window` as an alias of the global object,
    // without `addEventListener`. Only browsers deliver `storage` events,
    // so subscribe only where the listener API exists.
    if (
      typeof window !== "undefined" &&
      typeof window.addEventListener === "function"
    ) {
      window.addEventListener("storage", onStorage);
      return () => window.removeEventListener("storage", onStorage);
    }
    return undefined;
  }, [sync]);

  return {
    session,
    resolved,
    userId: session.userId,
    tenantId: session.tenantId,
    isAdmin: session.isAdmin,
    isAuthenticated: session.userId != null,
    selectOrg: (orgId: string) => sync.selectOrg(orgId),
    clearOrg: () => sync.clearOrg(),
    signOut: () => sync.signOut(),
    refresh: () => sync.notifySessionChanged(),
  };
}
