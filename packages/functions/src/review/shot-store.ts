// Screenshots waiting to be sent, kept in IndexedDB: a 2 MB image does not
// fit in sessionStorage, and a review can span full page loads. The key is
// the review's random id and the note number, so two tabs do not read each
// other's images. An image is deleted when its note is sent or deleted, when
// the review ends, and when its pass has expired: by the toolbar as it
// starts, or by the loader on any later page of the app (it reads the time
// in localStorage). Every call resolves even when IndexedDB is off; the note
// then goes without its shot.
//
// 0.22.110 and older use their own database, at version 1, with an image as a
// plain string under the note number alone. `adoptOldShots` takes from it the
// images of the review that has the notes. A tab with an older toolbar can
// still use that database, so its version and the shape of its entries stay
// as they are.

const DB_NAME = "pylon-review-shots";
const OLD_DB_NAME = "pylon-review";
const STORE = "shots";
/** localStorage: when the last pass that stored an image expires, in ms. The loader reads it. */
export const SHOTS_UNTIL_KEY = "pylon:review-shots-until";
/** localStorage: when the loader deletes the older toolbar's database, in ms. */
export const OLD_SHOTS_UNTIL_KEY = "pylon:review-old-shots-until";

/** How long an old image that no open review has claimed is kept, in ms. */
const OLD_SHOT_KEEP_MS = 7 * 24 * 60 * 60 * 1000;

interface StoredShot {
  image: string;
  /** Ms. */
  until: number;
}

function open(): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, 1);
      req.onupgradeneeded = () => req.result.createObjectStore(STORE);
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

/** The older toolbar's database, or null when this browser has none. */
function openOld(): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(OLD_DB_NAME);
      // It does not exist: do not make an empty one.
      req.onupgradeneeded = () => req.transaction?.abort();
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function run<T>(
  mode: IDBTransactionMode,
  fn: (store: IDBObjectStore) => IDBRequest<T>,
  database: () => Promise<IDBDatabase | null> = open,
): Promise<T | null> {
  const db = await database();
  if (!db) return null;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, mode);
      const req = fn(tx.objectStore(STORE));
      tx.oncomplete = () => {
        db.close();
        resolve(req.result);
      };
      tx.onabort = () => {
        db.close();
        resolve(null);
      };
    } catch {
      db.close();
      resolve(null);
    }
  });
}

const keyOf = (review: string, n: number) => `${review}:${n}`;

/** Makes the loader keep the images until `until` ms. False when it cannot. */
function keepUntil(until: number): boolean {
  try {
    const current = Number(localStorage.getItem(SHOTS_UNTIL_KEY)) || 0;
    localStorage.setItem(SHOTS_UNTIL_KEY, String(Math.max(current, until)));
    return true;
  } catch {
    return false;
  }
}

/** Stores an image until its pass expires, at `until` ms. */
export async function putShot(review: string, n: number, image: string, until: number): Promise<boolean> {
  // Without the time the loader cannot delete the image later.
  if (!keepUntil(until)) return false;
  const shot: StoredShot = { image, until };
  return (await run("readwrite", (s) => s.put(shot, keyOf(review, n)))) !== null;
}

export async function getShot(review: string, n: number): Promise<string | null> {
  const shot = await run<StoredShot | undefined>("readonly", (s) => s.get(keyOf(review, n)));
  return shot?.image ?? null;
}

export async function deleteShot(review: string, n: number): Promise<void> {
  await run("readwrite", (s) => s.delete(keyOf(review, n)));
}

/** Deletes the images of one review. */
export async function clearShots(review: string): Promise<void> {
  await run("readwrite", (s) => s.delete(IDBKeyRange.bound(`${review}:`, `${review};`, false, true)));
}

/**
 * Moves the images that an older toolbar stored for the notes `numbers` to
 * `review`, until its pass expires at `until` ms. The other old images can
 * belong to a review in another tab: they stay for a limited time.
 */
export async function adoptOldShots(review: string, numbers: readonly number[], until: number): Promise<void> {
  const stored = (await run("readonly", (s) => s.getAllKeys(), openOld)) ?? [];
  let left = false;
  for (const n of stored) {
    const moved = typeof n === "number" && numbers.includes(n) && (await adoptOldShot(review, n, until));
    if (!moved) left = true;
  }
  if (left) keepOldForAWhile();
}

async function adoptOldShot(review: string, n: number, until: number): Promise<boolean> {
  if ((await getShot(review, n)) !== null) return false;
  const image = await run<unknown>("readonly", (s) => s.get(n), openOld);
  if (typeof image !== "string" || !(await putShot(review, n, image, until))) return false;
  await run(
    "readwrite",
    (s) => {
      const now = s.get(n);
      // An older toolbar in another tab can have stored its own image here.
      now.addEventListener("success", () => {
        if (now.result === image) s.delete(n);
      });
      return now;
    },
    openOld,
  );
  return true;
}

/** Sets when the loader deletes the older toolbar's database, once. */
function keepOldForAWhile(): void {
  try {
    if (localStorage.getItem(OLD_SHOTS_UNTIL_KEY)) return;
    localStorage.setItem(OLD_SHOTS_UNTIL_KEY, String(Date.now() + OLD_SHOT_KEEP_MS));
  } catch {
    // Storage off: the loader does nothing here either.
  }
}

/** Deletes the images whose pass has expired. */
export async function deleteExpiredShots(nowMs: number): Promise<void> {
  await run("readwrite", (s) => {
    const req = s.openCursor();
    req.addEventListener("success", () => {
      const cursor = req.result;
      if (!cursor) return;
      if (!((cursor.value as StoredShot).until > nowMs)) cursor.delete();
      cursor.continue();
    });
    return req;
  });
}
