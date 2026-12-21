/** The sync engine's connection state, from `useSyncStatus()`. */
export type ConnectionStatus = "connecting" | "connected" | "reconnecting" | "offline";

export type SyncState = "live" | "connecting" | "offline";

/**
 * The text and the dot style for the sync status. `online` is
 * `navigator.onLine`: with no network the engine keeps trying to reconnect,
 * and the user sees "Offline".
 */
export function syncLabel(status: ConnectionStatus, online: boolean): { label: string; state: SyncState } {
  if (!online || status === "offline") return { label: "Offline", state: "offline" };
  if (status === "connected") return { label: "Live", state: "live" };
  if (status === "connecting") return { label: "Connecting…", state: "connecting" };
  return { label: "Reconnecting…", state: "connecting" };
}

/** "N changes not sent", or null when every change is on the server. */
export function unsentLabel(count: number): string | null {
  if (count <= 0) return null;
  return count === 1 ? "1 change not sent" : `${count} changes not sent`;
}
