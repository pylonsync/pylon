import { callFn } from "@pylonsync/react";

/**
 * Asks the server for demo signups (functions/seedDemo.ts). The server
 * writes nothing outside `pylon dev`.
 *
 * The README says to delete functions/seedDemo.ts and lib/demo.ts once
 * there are real signups. After that the server answers FN_NOT_FOUND, which
 * is expected, so it resolves. Any other failure rejects.
 */
export async function requestDemoSignups(call: typeof callFn = callFn): Promise<void> {
  try {
    await call("seedDemo", {});
  } catch (err) {
    if ((err as { code?: string } | null)?.code === "FN_NOT_FOUND") return;
    throw err;
  }
}
