"use client";

import { useRouter, useSearchParams, type PylonRouter } from "@pylonsync/react";

/**
 * The open task of a project page, kept in the URL as `?task=<id>`, so a
 * shared link, ⌘K and the Back button agree.
 *
 * - Opening a task from the board adds one history entry.
 * - Closing that task goes back to the board entry, so the next Back leaves
 *   the page.
 * - Opening a task while another is open replaces the entry.
 * - Closing a task that a link opened replaces the entry with the board.
 *
 * The board and ⌘K both open tasks with `openTaskHref`. A task entry that
 * sits on top of its board entry carries a mark in its history state, so
 * the mark survives Back, Forward and a reload.
 */
export function useOpenTask(projectId: string) {
  const router = useRouter();
  // `?task=` with no id shows no task.
  const openTaskId = useSearchParams().get("task") || null;
  const board = `/projects/${projectId}`;
  return {
    openTaskId,
    open(taskId: string) {
      openTaskHref(router, `${board}?task=${encodeURIComponent(taskId)}`);
    },
    close() {
      if (!openTaskId) return;
      if (isOverBoard()) router.back();
      else router.replace(board);
    },
  };
}

/** The history state key of the mark. */
const OVER_BOARD = "projectsTaskOverBoard";

/** The URL whose history entry gets the mark when the navigation lands. */
let markOnArrival: string | null = null;

function isOverBoard(): boolean {
  const state = window.history.state as Record<string, unknown> | null;
  return state?.[OVER_BOARD] === true;
}

function here(): string {
  return window.location.pathname + window.location.search;
}

/** The path without trailing slashes. The router reads `/projects/p1/` as
 *  `/projects/p1`. */
function normalPath(pathname: string): string {
  return pathname.replace(/\/+$/, "") || "/";
}

/**
 * Put the mark on the current entry when it is the one a navigation was
 * waiting for. The runtime writes the entry's state when it pushes or
 * replaces, so the mark goes on after that. A navigation that lands on
 * another URL replaced the one that was waiting, so the mark is dropped.
 */
function markArrivedEntry() {
  if (markOnArrival === null) return;
  const arrived = here() === markOnArrival;
  markOnArrival = null;
  if (arrived) window.history.replaceState({ ...(window.history.state ?? {}), [OVER_BOARD]: true }, "");
}

if (typeof window !== "undefined") {
  window.addEventListener("pylon:navigation", markArrivedEntry);
  // Back and Forward cancel a navigation still on the way, and the entry
  // they show keeps its own state. The capture phase runs this before the
  // runtime's popstate listener, which announces the traversal.
  window.addEventListener(
    "popstate",
    () => {
      markOnArrival = null;
    },
    { capture: true },
  );
}

/**
 * Open the task sheet at `href` (`/projects/<id>?task=<taskId>`).
 *
 * - From the same project's board: push, and mark the entry.
 * - While a task of the same project is open: replace, and keep the mark.
 * - From any other page: push, with no mark, so closing shows the board.
 */
export function openTaskHref(router: PylonRouter, href: string) {
  const target = new URL(href, window.location.href);
  const current = new URL(window.location.href);
  const targetPath = target.pathname + target.search;
  const samePage = normalPath(target.pathname) === normalPath(current.pathname);
  if (samePage && current.searchParams.get("task")) {
    markOnArrival = isOverBoard() ? targetPath : null;
    router.replace(href);
  } else {
    markOnArrival = samePage ? targetPath : null;
    router.push(href);
  }
}
