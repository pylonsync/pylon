import { toast } from "@/components/ui/toast";

/**
 * Run an action. If it fails, show `title` and the error in a toast, then
 * throw again so the dialog that started it stays open.
 */
export async function reportFailure<T>(title: string, action: () => Promise<T>): Promise<T> {
  try {
    return await action();
  } catch (err) {
    toast(title, { description: err instanceof Error ? err.message : undefined });
    throw err;
  }
}
