"use client";

import { useEffect, useRef } from "react";
import { useRouter, useSearchParams } from "@pylonsync/react";

/**
 * The open task of a project page, kept in the URL as `?task=<id>`, so a
 * shared link, ⌘K and the Back button agree.
 *
 * - Opening a task from the board adds one history entry.
 * - Closing that task goes back to the board entry, so the next Back leaves
 *   the page.
 * - Opening a task while another is open replaces the entry.
 * - Closing a task that a link opened replaces the entry with the board.
 */
export function useOpenTask(projectId: string) {
  const router = useRouter();
  const openTaskId = useSearchParams().get("task");
  // True while the task entry is one that `open` pushed on top of the board.
  const pushed = useRef(false);
  useEffect(() => {
    if (!openTaskId) pushed.current = false;
  }, [openTaskId]);

  const board = `/projects/${projectId}`;
  return {
    openTaskId,
    open(taskId: string) {
      const href = `${board}?task=${encodeURIComponent(taskId)}`;
      if (openTaskId) {
        router.replace(href);
      } else {
        pushed.current = true;
        router.push(href);
      }
    },
    close() {
      if (!openTaskId) return;
      if (pushed.current) {
        pushed.current = false;
        router.back();
      } else {
        router.replace(board);
      }
    },
  };
}
