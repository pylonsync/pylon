// Parse one live text frame from the sync socket or SSE stream.

import type { ChangeEvent } from "../types";

export type LiveFrame =
  | { kind: "change"; change: ChangeEvent }
  | { kind: "message"; message: Record<string, unknown> }
  | { kind: "malformed" };

const CHANGE_KINDS = new Set(["insert", "update", "delete"]);

/**
 * A change carries a positive `seq`, string `entity` and `row_id`, and a
 * `kind` of insert, update or delete (`type`, when present, is "change").
 * Every other server frame carries a string `type` other than "change".
 * Anything else, including a frame shaped like a change that is missing
 * a field or has another `kind`, is malformed.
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
  const changeShaped =
    msg.type === "change" ||
    (typeof msg.seq === "number" && typeof msg.entity === "string" && typeof msg.kind === "string");
  if (changeShaped) {
    const whole =
      typeof msg.seq === "number" &&
      Number.isSafeInteger(msg.seq) &&
      msg.seq > 0 &&
      typeof msg.entity === "string" &&
      typeof msg.row_id === "string" &&
      typeof msg.kind === "string" &&
      CHANGE_KINDS.has(msg.kind);
    return whole
      ? { kind: "change", change: msg as unknown as ChangeEvent }
      : { kind: "malformed" };
  }
  if (typeof msg.type === "string") return { kind: "message", message: msg };
  return { kind: "malformed" };
}
