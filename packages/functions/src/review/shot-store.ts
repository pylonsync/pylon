// Screenshots waiting to be sent, kept in IndexedDB by note number: a 2 MB
// image does not fit in sessionStorage, and a review can span full page
// loads. Cleared when the notes are sent or the review ends. Every call
// resolves even when IndexedDB is off; the note then goes without its shot.

const DB_NAME = "pylon-review";
const STORE = "shots";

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

async function run<T>(mode: IDBTransactionMode, fn: (store: IDBObjectStore) => IDBRequest<T>): Promise<T | null> {
  const db = await open();
  if (!db) return null;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE, mode);
      const req = fn(tx.objectStore(STORE));
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
      tx.oncomplete = () => db.close();
    } catch {
      resolve(null);
    }
  });
}

export async function putShot(n: number, dataUrl: string): Promise<boolean> {
  return (await run("readwrite", (s) => s.put(dataUrl, n))) !== null;
}

export async function getShot(n: number): Promise<string | null> {
  const value = await run<unknown>("readonly", (s) => s.get(n));
  return typeof value === "string" ? value : null;
}

export async function deleteShot(n: number): Promise<void> {
  await run("readwrite", (s) => s.delete(n));
}

export async function clearShots(): Promise<void> {
  await run("readwrite", (s) => s.clear());
}
