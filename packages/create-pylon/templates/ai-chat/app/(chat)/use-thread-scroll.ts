"use client";

import { useEffect, useRef, useState } from "react";

/**
 * Keeps the thread pinned to the newest message while the reader is near the
 * bottom. Opening a conversation starts at its newest message; the new-chat
 * screen starts at the top. `contentKey` changes when text is added.
 */
export function useThreadScroll(conversationKey: string | null, empty: boolean, contentKey: string) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const [showJump, setShowJump] = useState(false);

  function onScroll() {
    const el = scrollRef.current;
    if (!el) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    pinned.current = distance < 120;
    setShowJump(distance > 400);
  }

  useEffect(() => {
    pinned.current = !empty;
    requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (el) el.scrollTop = empty ? 0 : el.scrollHeight;
    });
  }, [conversationKey, empty]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [contentKey]);

  function jumpToBottom() {
    const el = scrollRef.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  }

  return { scrollRef, onScroll, showJump, jumpToBottom };
}
