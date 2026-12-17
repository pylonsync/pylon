import { toast } from "@/components/ui/toast";
import { reportFailure } from "./report-failure";

/**
 * Run a write, then refresh the list, then show `done`.
 *
 * - A failed write shows `title` and throws, so the form stays open.
 * - A failed refresh does not throw: the write is done, and a retry would
 *   write it again. The `done` message tells the person to reload the page,
 *   so one message carries both results.
 */
export async function saveThenRefresh<T>(
  title: string,
  write: () => Promise<T>,
  refresh: () => Promise<void>,
  done: string,
): Promise<T> {
  const result = await reportFailure(title, write);
  let refreshed = true;
  try {
    await refresh();
  } catch {
    refreshed = false;
  }
  toast(done, refreshed ? undefined : { description: "The list did not refresh. Reload the page." });
  return result;
}
