"use client";

import { useCallback, useEffect, useRef, useState } from "react";

interface Pending {
  id: string;
  /** The open note when the request started. */
  from: string | null;
}

/**
 * Opens a note that the server made (a duplicate) once the live query has
 * it, or after `timeoutMs`, so the pane does not show "Note not found" for
 * the moment before it arrives.
 *
 * It opens the note only while the person stays on the note that started
 * the request. A move to another note cancels it, also when the person
 * comes back before the request ends.
 *
 * Call the returned function when the request starts. It gives a function
 * to call with the new note's id when the request ends.
 */
export function useOpenWhenLoaded({
  ids,
  currentId,
  navigate,
  timeoutMs = 5000,
}: {
  ids: string[];
  currentId: string | null;
  navigate: (id: string) => void;
  timeoutMs?: number;
}) {
  const [pending, setPending] = useState<Pending | null>(null);
  // Counts the moves between notes. Read when a request ends, which can be
  // renders after it started.
  const moves = useRef({ id: currentId, count: 0 });
  if (moves.current.id !== currentId) moves.current = { id: currentId, count: moves.current.count + 1 };
  const loaded = pending !== null && ids.includes(pending.id);
  const moved = pending !== null && pending.from !== currentId;

  useEffect(() => {
    if (!pending) return;
    if (moved) {
      setPending(null);
      return;
    }
    const open = () => {
      setPending(null);
      navigate(pending.id);
    };
    if (loaded) {
      open();
      return;
    }
    const timer = window.setTimeout(open, timeoutMs);
    return () => window.clearTimeout(timer);
  }, [pending, loaded, moved, navigate, timeoutMs]);

  /** Starts a request on the open note. The result opens `id` when it loads, if the person did not move. */
  return useCallback(() => {
    const start = moves.current;
    return (id: string) => {
      if (moves.current !== start) return;
      setPending({ id, from: start.id });
    };
  }, []);
}
