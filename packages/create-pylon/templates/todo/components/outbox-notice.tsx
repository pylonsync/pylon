"use client";

import { useEffect, useState } from "react";
import { CircleAlert, CloudOff } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { describeWrite, pendingNotice, SLOW_MS, type OutboxWrite, type Todo } from "@/lib/todos";

/**
 * The changes on this device that the server has not applied.
 *
 * Every write waits in a queue (`pending`) until the server answers. The
 * queue gets a notice when the app is offline, or when a write waits longer
 * than SLOW_MS. A write that the server refuses moves to `failed`. Each
 * failed write shows what it tried to do, the todo, and Retry and Dismiss.
 */
export function OutboxNotice({
  pending,
  failed,
  todos,
  offline,
  onRetry,
  onDismiss,
}: {
  pending: OutboxWrite[];
  failed: OutboxWrite[];
  todos: Todo[];
  offline: boolean;
  onRetry: (id: string) => void;
  onDismiss: (id: string) => void;
}) {
  const [now, setNow] = useState(() => Date.now());
  // Render again when the oldest queued write reaches SLOW_MS.
  const oldest = pending.reduce((min, w) => Math.min(min, w.createdAt ?? Infinity), Infinity);
  useEffect(() => {
    if (offline || !Number.isFinite(oldest)) return;
    const wait = oldest + SLOW_MS - Date.now();
    if (wait <= 0) {
      setNow(Date.now());
      return;
    }
    const id = window.setTimeout(() => setNow(Date.now()), wait);
    return () => window.clearTimeout(id);
  }, [oldest, offline]);

  const notice = pendingNotice(pending, now, offline);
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
            </AlertDescription>
            {/* Below the text, not in AlertAction: AlertAction keeps room
                for one button, and the title runs under two. */}
            <div className="col-start-2 mt-1.5 flex gap-1">
              <Button size="xs" variant="outline" onClick={() => onRetry(write.id)}>
                Retry
              </Button>
              <Button size="xs" variant="ghost" onClick={() => onDismiss(write.id)}>
                Dismiss
              </Button>
            </div>
          </Alert>
        );
      })}
    </div>
  );
}
