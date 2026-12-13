// Parse one live text frame from the sync socket or SSE stream.

import type { ChangeEvent } from "../types";

export type LiveFrame =
  | { kind: "change"; change: ChangeEvent }
  | { kind: "message"; message: Record<string, unknown> }
  | { kind: "malformed" };

/**
 * A change carries a positive `seq`, `entity`, `row_id` and `kind`
 * (`type`, when present, is "change"). Every other server frame carries a
 * string `type`. Anything else, including a change without `row_id`, is
 * malformed.
 */
export function parseLiveFrame(text: string): LiveFrame {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return { kind: "malformed" };
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return { kind: "malformed" };
  }
  const msg = value as Record<string, unknown>;
  if (
    typeof msg.seq === "number" &&
    msg.seq > 0 &&
    typeof msg.entity === "string" &&
    typeof msg.kind === "string"
  ) {
    if (typeof msg.row_id !== "string") return { kind: "malformed" };
    return { kind: "change", change: msg as unknown as ChangeEvent };
  }
  if (typeof msg.type === "string") return { kind: "message", message: msg };
  return { kind: "malformed" };
}
