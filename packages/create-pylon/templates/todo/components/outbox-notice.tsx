"use client";

import { useEffect, useRef, useState } from "react";
import { CircleAlert, CloudOff } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { describeWrite, pendingNotice, SLOW_MS, type OutboxWrite, type Todo } from "@/lib/todos";

/**
 * The changes on this device that the server has not applied.
 *
 * Every write waits in a queue (`pending`) until the server answers. The
 * queue gets a notice when the app is offline, or when a write waits longer
 * than SLOW_MS, counted from when its id first shows in `pending` (a Retry
 * is a new id). A write that the server refuses moves to `failed`. Each
 * failed write shows what it tried to do, the todo, and Retry and Discard.
 * It stays until the user picks one. Retry sends the write again, so it
 * replaces later changes to the same field.
 */
export function OutboxNotice({
  pending,
  failed,
  todos,
  offline,
  onRetry,
  onDiscard,
}: {
  pending: OutboxWrite[];
  failed: OutboxWrite[];
  todos: Todo[];
  offline: boolean;
  onRetry: (id: string) => void;
  onDiscard: (id: string) => void;
}) {
  const queuedAt = useQueuedAt(pending);
  const [, setTick] = useState(0);
  const now = Date.now();
  const notice = pendingNotice(pending, now, offline, queuedAt);
  // Render again when the oldest queued write reaches SLOW_MS, also when
  // that time passed between this render and the effect.
  const oldest = pending.reduce((min, w) => Math.min(min, queuedAt(w)), Infinity);
  const slow = notice === "slow";
  useEffect(() => {
    if (offline || slow || !Number.isFinite(oldest)) return;
    const wait = oldest + SLOW_MS - Date.now();
    if (wait <= 0) {
      setTick((n) => n + 1);
      return;
    }
    const id = window.setTimeout(() => setTick((n) => n + 1), wait);
    return () => window.clearTimeout(id);
  }, [oldest, offline, slow]);

  if (notice === null && failed.length === 0) return null;
  return (
    <div className="flex flex-col gap-2">
      {notice !== null ? (
        <Alert>
          <CloudOff />
          <AlertTitle>
            {pending.length} {pending.length === 1 ? "change is" : "changes are"} not synced
          </AlertTitle>
          <AlertDescription>
            {notice === "offline"
              ? "The changes sync when the connection comes back."
              : "The server has not confirmed the changes."}
          </AlertDescription>
        </Alert>
      ) : null}
      {failed.map((write) => {
        const { action, title } = describeWrite(write, todos);
        return (
          <Alert key={write.id} variant="destructive">
            <CircleAlert />
            <AlertTitle>{action}</AlertTitle>
            <AlertDescription className="[overflow-wrap:anywhere]">
              {title ? <span className="line-clamp-2">“{title}”</span> : null}
              <span className="block">{write.error ?? "No reason was given."}</span>
              <span className="block">Retry sends it again and replaces later changes to this todo.</span>
            </AlertDescription>
            {/* Below the text, not in AlertAction: AlertAction keeps room
                for one button, and the title runs under two. */}
            <div className="col-start-2 mt-1.5 flex gap-1">
              <Button size="xs" variant="outline" onClick={() => onRetry(write.id)}>
                Retry
              </Button>
              <Button size="xs" variant="ghost" onClick={() => onDiscard(write.id)}>
                Discard
              </Button>
            </div>
          </Alert>
        );
      })}
    </div>
  );
}

/** The time each queued write's id first showed in `pending`. */
function useQueuedAt(pending: OutboxWrite[]): (write: OutboxWrite) => number {
  const seen = useRef(new Map<string, number>());
  const now = Date.now();
  const next = new Map<string, number>();
  for (const w of pending) next.set(w.id, seen.current.get(w.id) ?? now);
  seen.current = next;
  return (w) => next.get(w.id) ?? now;
}
