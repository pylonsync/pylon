/**
 * Calls a server function that the app can do without, such as seedDemo,
 * which the README says to delete. A missing function is not an error. Any
 * other failure throws.
 */
export async function callOptional(call: () => Promise<unknown>): Promise<void> {
  try {
    await call();
  } catch (error) {
    if ((error as { code?: unknown } | null)?.code === "FN_NOT_FOUND") return;
    throw error;
  }
}
