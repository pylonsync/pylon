// Parse one live text frame from the sync socket or SSE stream.

import type { ChangeEvent } from "../types";

export type LiveFrame =
  | { kind: "change"; change: ChangeEvent }
  | { kind: "message"; message: Record<string, unknown> }
  | { kind: "malformed" };

const CHANGE_KINDS = new Set(["insert", "update", "delete"]);

/**
 * A frame with a string `type` other than "change" is a message, whatever
 * other fields it carries: presence and topic frames hold another client's
 * data. A change has `type` "change" or no `type`, a positive `seq`, string
 * `entity` and `row_id`, and a `kind` of insert, update or delete. Anything
 * else is malformed.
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
  if (typeof msg.type === "string" && msg.type !== "change") {
    return { kind: "message", message: msg };
  }
  const whole =
    (msg.type === undefined || msg.type === "change") &&
    typeof msg.seq === "number" &&
    Number.isSafeInteger(msg.seq) &&
    msg.seq > 0 &&
    typeof msg.entity === "string" &&
    typeof msg.row_id === "string" &&
    typeof msg.kind === "string" &&
    CHANGE_KINDS.has(msg.kind);
  return whole ? { kind: "change", change: msg as unknown as ChangeEvent } : { kind: "malformed" };
}
