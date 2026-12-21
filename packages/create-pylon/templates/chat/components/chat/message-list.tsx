"use client";

import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { groupMessages, type ChatMember, type ChatMessage } from "@/lib/chat";
import { ChannelIntro, DayDivider, MessageRow } from "./message-row";

interface MessageListProps {
  channelName: string;
  channelTopic: string;
  /** Sorted oldest first. */
  messages: ChatMessage[];
  members: Map<string, ChatMember>;
  selfId: string;
  /** Stable: the rows are memoized on it. */
  onRequestDelete: (id: string) => void;
}

/** Distance from the bottom, in px, that still counts as "at the bottom". */
const STICK_THRESHOLD = 96;

/**
 * The conversation for one channel. Render it with `key={channelId}` so a
 * channel switch starts at the bottom with fresh scroll state. Keeps the newest message in view while the reader is at
 * the bottom, and always after they send. When they have scrolled up to read
 * history, new messages from others show a "New messages" button instead of
 * yanking the scroll position.
 */
export function MessageList({
  channelName,
  channelTopic,
  messages,
  members,
  selfId,
  onRequestDelete,
}: MessageListProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const atBottomRef = useRef(true);
  const lastCountRef = useRef(0);
  const lastIdRef = useRef<string | null>(null);
  // Rows already on screen when the list first filled. They render without
  // the entrance animation; rows that arrive later get it.
  const [knownIds] = useState(() => new Set(messages.map((m) => m.id)));
  const [unseen, setUnseen] = useState(0);

  const groups = useMemo(() => groupMessages(messages), [messages]);
  // No entrance animation while the list is still empty: the first rows to
  // arrive are history, not new messages.
  const animateNew = lastCountRef.current > 0;

  // Follow new rows when the reader is at the bottom or sent the row. The
  // first fill (on mount, or when the replica loads) jumps without animating.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    const previous = lastCountRef.current;
    const added = messages.length - previous;
    lastCountRef.current = messages.length;
    if (!el || added <= 0) return;
    if (previous === 0) {
      lastIdRef.current = messages[messages.length - 1]?.id ?? null;
      for (const m of messages) knownIds.add(m.id);
      el.scrollTop = el.scrollHeight;
      return;
    }
    const last = messages[messages.length - 1];
    const previousLastId = lastIdRef.current;
    lastIdRef.current = last?.id ?? null;
    // Rows that sorted in above the newest one are history catching up, not
    // new messages: keep the view pinned if it was, and count nothing.
    if (last?.id === previousLastId) {
      if (atBottomRef.current) el.scrollTop = el.scrollHeight;
      return;
    }
    // An instant pin: a smooth scroll can emit a mid-animation scroll event
    // that reads as "not at the bottom" when the next row lands.
    if (atBottomRef.current || last?.authorId === selfId) {
      el.scrollTop = el.scrollHeight;
      atBottomRef.current = true;
      setUnseen(0);
    } else {
      const fromOthers = messages.slice(-added).filter((m) => m.authorId !== selfId).length;
      if (fromOthers > 0) setUnseen((n) => n + fromOthers);
    }
  }, [messages, selfId, knownIds]);

  // Stay pinned to the newest message when the viewport shrinks (the phone
  // keyboard opens) or the composer grows.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (atBottomRef.current) el.scrollTop = el.scrollHeight;
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  function onScroll() {
    const el = scrollRef.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < STICK_THRESHOLD;
    atBottomRef.current = atBottom;
    if (atBottom && unseen) setUnseen(0);
  }

  function jumpToLatest() {
    const el = scrollRef.current;
    el?.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    setUnseen(0);
  }

  let previousDay: string | null = null;

  return (
    <div className="relative min-h-0 flex-1">
      <div
        ref={scrollRef}
        onScroll={onScroll}
        role="log"
        aria-live="polite"
        aria-label={`Messages in #${channelName}`}
        className="scroll-area h-full overflow-y-auto overscroll-contain"
      >
        <div className="flex min-h-full max-w-4xl flex-col justify-end px-3 pt-10 pb-4 sm:px-5">
          <ChannelIntro name={channelName} topic={channelTopic} empty={messages.length === 0} />

          {groups.map((group) => {
            const first = group.messages[0];
            const showDay = group.day !== null && group.day !== previousDay;
            if (group.day !== null) previousDay = group.day;
            const author = members.get(group.authorId);
            const name = author?.name ?? "Someone";
            const isSelf = group.authorId === selfId;
            return (
              <Fragment key={group.key}>
                {showDay && first.createdAt ? <DayDivider iso={first.createdAt} /> : null}
                <section className="group/msggroup mt-3 first:mt-0" aria-label={`${name}`}>
                  {group.messages.map((m, i) => (
                    <MessageRow
                      key={m.id}
                      message={m}
                      head={i === 0}
                      name={name}
                      isSelf={isSelf}
                      animate={animateNew && !knownIds.has(m.id)}
                      onRequestDelete={onRequestDelete}
                    />
                  ))}
                </section>
              </Fragment>
            );
          })}
        </div>
      </div>

      <Button
        onClick={jumpToLatest}
        aria-hidden={unseen === 0}
        tabIndex={unseen === 0 ? -1 : 0}
        className={cn(
          "absolute bottom-3 left-1/2 -translate-x-1/2 rounded-full bg-foreground px-3.5 text-background shadow-float transition-all duration-300 ease-out-soft hover:bg-foreground/90",
          unseen > 0 ? "translate-y-0 opacity-100" : "pointer-events-none translate-y-2 opacity-0",
        )}
      >
        <ArrowDown />
        {unseen === 1 ? "1 new message" : `${unseen} new messages`}
      </Button>
    </div>
  );
}

