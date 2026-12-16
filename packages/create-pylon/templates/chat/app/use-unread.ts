"use client";

import { useCallback, useEffect, useState } from "react";

/**
 * Per-channel "last message seen" marks for unread badges, kept per browser
 * in localStorage. `startAt` is the server time from joinChat: a channel
 * without a mark starts there, so a first visit shows no badges and later
 * messages count.
 */
export function useLastSeen(selfId: string, channelIds: string[], startAt: string | null) {
  const key = `chat:lastSeen:${selfId}`;
  const [map, setMap] = useState<Record<string, string>>(() => readMarks(key));

  useEffect(() => {
    if (!startAt) return;
    const missing = channelIds.filter((id) => !map[id]);
    if (missing.length === 0) return;
    setMap((prev) => {
      const next = { ...prev };
      for (const id of missing) next[id] ??= startAt;
      writeMarks(key, next);
      return next;
    });
  }, [channelIds, map, key, startAt]);

  const mark = useCallback(
    (channelId: string, iso: string) => {
      setMap((prev) => {
        if (prev[channelId] && prev[channelId] >= iso) return prev;
        const next = { ...prev, [channelId]: iso };
        writeMarks(key, next);
        return next;
      });
    },
    [key],
  );

  return { map, mark };
}

function readMarks(key: string): Record<string, string> {
  try {
    const raw = window.localStorage.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === "object" ? (parsed as Record<string, string>) : {};
  } catch {
    return {};
  }
}

function writeMarks(key: string, marks: Record<string, string>) {
  try {
    window.localStorage.setItem(key, JSON.stringify(marks));
  } catch {
    // Storage can be full or blocked (private mode). Unread badges then reset per visit.
  }
}

/** True while the tab is in the background. */
export function usePageHidden(): boolean {
  const [hidden, setHidden] = useState(() => document.visibilityState === "hidden");
  useEffect(() => {
    const update = () => setHidden(document.visibilityState === "hidden");
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, []);
  return hidden;
}
