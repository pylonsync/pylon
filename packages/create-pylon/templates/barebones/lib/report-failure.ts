import { toast } from "@/components/ui/toast";

/**
 * Run an action. If it fails, show `title` and the error in a toast, then
 * throw again so the caller can keep its state (a dialog stays open, the
 * editor shows "Not saved").
 */
export async function reportFailure<T>(title: string, action: () => Promise<T>): Promise<T> {
  try {
    return await action();
  } catch (err) {
    toast.error(title, { description: err instanceof Error ? err.message : String(err) });
    throw err;
  }
}
