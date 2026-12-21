import { callFn } from "@pylonsync/react";

/**
 * Asks the server for demo signups (functions/seedDemo.ts). The server
 * writes nothing outside `pylon dev`.
 *
 * The README lists the demo code to remove once there are real signups,
 * this file included. When only functions/seedDemo.ts is gone, the server
 * answers FN_NOT_FOUND, and this resolves. Any other failure rejects.
 */
export async function requestDemoSignups(call: typeof callFn = callFn): Promise<void> {
  try {
    await call("seedDemo", {});
  } catch (err) {
    if ((err as { code?: string } | null)?.code === "FN_NOT_FOUND") return;
    throw err;
  }
}
