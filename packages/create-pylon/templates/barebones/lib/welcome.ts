import { APP_NAME } from "@/lib/app";
import type { NoteRow } from "@/lib/notes";

/** The localStorage key that records that this browser made the welcome note. */
export const WELCOME_KEY = "__APP_NAME_KEBAB__:welcome-note";

export const WELCOME_NOTE: Pick<NoteRow, "title" | "body" | "pinned"> = {
  title: `Welcome to ${APP_NAME}`,
  body: [
    "Notes save as you type.",
    "",
    "Open this page in a second tab and edit this note there. The change shows here.",
    "",
    "Press Alt+N to make a note. Press / to search.",
    "",
    "Data model: app.ts",
    "Screens: app/(app)",
    "Components: components/",
    "",
    "The kit gallery is at /internal/components.",
  ].join("\n"),
  pinned: true,
};

interface WelcomeDeps {
  storage: Pick<Storage, "getItem" | "setItem" | "removeItem">;
  /** Inserts the note. */
  create: (note: typeof WELCOME_NOTE) => Promise<unknown>;
  /** Runs `task` while no other tab runs it. Defaults to `navigator.locks`. */
  exclusive?: (task: () => Promise<void>) => Promise<void>;
}

async function browserLock(task: () => Promise<void>): Promise<void> {
  if (typeof navigator !== "undefined" && navigator.locks) {
    await navigator.locks.request(WELCOME_KEY, task);
    return;
  }
  await task();
}

/**
 * Makes the welcome note once per browser. The flag is set before the
 * insert, so a note the user deletes does not come back. A failed insert
 * clears the flag. The lock stops two tabs that open at the same time from
 * both making one.
 */
export async function createWelcomeOnce({ storage, create, exclusive = browserLock }: WelcomeDeps): Promise<boolean> {
  let made = false;
  await exclusive(async () => {
    if (storage.getItem(WELCOME_KEY)) return;
    storage.setItem(WELCOME_KEY, new Date().toISOString());
    try {
      await create(WELCOME_NOTE);
    } catch (err) {
      // Not made: let the next visit try again.
      storage.removeItem(WELCOME_KEY);
      throw err;
    }
    made = true;
  });
  return made;
}
