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
 * the request. A move to another note cancels it.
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
  // Read when a request ends, which can be renders after it started.
  const currentRef = useRef(currentId);
  currentRef.current = currentId;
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

  /** Open `id` when it loads, if the open note is still `from`. */
  return useCallback((id: string, from: string | null) => {
    if (from !== currentRef.current) return;
    setPending({ id, from });
  }, []);
}
