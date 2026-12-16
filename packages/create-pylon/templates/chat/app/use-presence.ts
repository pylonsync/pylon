"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useRoom } from "@pylonsync/react";
import type { ChatMember } from "@/lib/chat";

/** Presence data each tab publishes to the room. Other clients control it, so it only feeds comparisons. */
interface Presence {
  channelId?: unknown;
  typingAt?: unknown;
}

const PRESENCE_ROOM = "chat:lobby";
/** A typing flag older than this is ignored, so a closed tab does not type forever. */
const TYPING_TTL_MS = 6000;
/** Minimum gap between "still typing" presence updates. */
const TYPING_REFRESH_MS = 2000;

/**
 * Who is online and who is typing in the open channel. Nothing about presence
 * is stored: it rides on one presence room.
 */
export function usePresence(
  selfId: string,
  channelId: string | undefined,
  memberFor: (userId: string) => ChatMember,
) {
  const room = useRoom(PRESENCE_ROOM, selfId, {
    initialPresence: { channelId: channelId ?? null, typingAt: 0 },
  });
  const { setPresence } = room;
  const lastTypingSentRef = useRef(0);

  useEffect(() => {
    if (!channelId) return;
    lastTypingSentRef.current = 0;
    setPresence({ channelId, typingAt: 0 });
  }, [channelId, setPresence]);

  const onTyping = useCallback(() => {
    if (!channelId) return;
    const now = Date.now();
    if (now - lastTypingSentRef.current < TYPING_REFRESH_MS) return;
    lastTypingSentRef.current = now;
    setPresence({ channelId, typingAt: now });
  }, [channelId, setPresence]);

  const onStopTyping = useCallback(() => {
    if (!channelId || lastTypingSentRef.current === 0) return;
    lastTypingSentRef.current = 0;
    setPresence({ channelId, typingAt: 0 });
  }, [channelId, setPresence]);

  const online = useMemo(() => {
    const seen = new Set<string>([selfId]);
    const list: ChatMember[] = [memberFor(selfId)];
    for (const p of room.peers) {
      if (seen.has(p.user_id)) continue;
      seen.add(p.user_id);
      list.push(memberFor(p.user_id));
    }
    return list;
  }, [room.peers, selfId, memberFor]);

  // Typing flags expire on this browser's clock: each new `typingAt` value a
  // peer publishes is stamped with the time it arrived here. A peer's own
  // clock (skewed, or set to a future time) never keeps a flag alive.
  const [typingReceived, setTypingReceived] = useState<Record<string, number>>({});
  useEffect(() => {
    setTypingReceived((prev) => {
      const next: Record<string, number> = {};
      for (const p of room.peers) {
        const data = (p.data ?? {}) as Presence;
        if (p.user_id === selfId || data.channelId !== channelId) continue;
        if (typeof data.typingAt !== "number" || data.typingAt <= 0) continue;
        const key = `${p.user_id}\u0000${data.typingAt}`;
        next[key] = prev[key] ?? Date.now();
      }
      return next;
    });
  }, [room.peers, selfId, channelId]);

  // Re-render once a second while a flag is live, so it disappears on time.
  const [now, setNow] = useState(() => Date.now());
  const hasTyping = Object.keys(typingReceived).length > 0;
  useEffect(() => {
    if (!hasTyping) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [hasTyping]);

  const typingIds = new Set<string>();
  for (const [key, receivedAt] of Object.entries(typingReceived)) {
    if (Math.max(now, receivedAt) - receivedAt < TYPING_TTL_MS) typingIds.add(key.split("\u0000")[0]);
  }
  const typingNames = [...typingIds].map((id) => memberFor(id).name);

  return { online, typingNames, onTyping, onStopTyping };
}
