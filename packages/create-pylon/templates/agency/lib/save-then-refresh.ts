import { reportFailure } from "./report-failure";

/**
 * Run a write, then refresh the list. A failed write shows `title` and
 * throws, so the form stays open. A failed refresh shows its own toast and
 * does not throw: the write is done, and a retry would write it again.
 */
export async function saveThenRefresh<T>(
  title: string,
  write: () => Promise<T>,
  refresh: () => Promise<void>,
): Promise<T> {
  const result = await reportFailure(title, write);
  await reportFailure("The list did not refresh. Reload the page.", refresh).catch(() => {});
  return result;
}
