"use client";

import { CircleAlert, CloudOff } from "lucide-react";
import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";

interface Write {
  id: string;
  kind: string;
  error?: string;
}

/**
 * The changes on this device that the server has not applied. A change made
 * offline waits in a queue (`pending`). A queued change that the server
 * later refuses moves to `failed`, with Retry and Dismiss.
 */
export function OutboxNotice({
  pending,
  failed,
  onRetry,
  onDismiss,
}: {
  pending: Write[];
  failed: Write[];
  onRetry: (id: string) => void;
  onDismiss: (id: string) => void;
}) {
  if (pending.length === 0 && failed.length === 0) return null;
  return (
    <div className="flex flex-col gap-2">
      {pending.length > 0 ? (
        <Alert>
          <CloudOff />
          <AlertTitle>
            {pending.length} {pending.length === 1 ? "change is" : "changes are"} not synced
          </AlertTitle>
          <AlertDescription>The changes sync when the connection comes back.</AlertDescription>
        </Alert>
      ) : null}
      {failed.map((write) => (
        <Alert key={write.id} variant="destructive">
          <CircleAlert />
          <AlertTitle>The server refused a change</AlertTitle>
          <AlertDescription className="[overflow-wrap:anywhere]">{write.error ?? "No reason was given."}</AlertDescription>
          <AlertAction className="flex gap-1">
            <Button size="xs" variant="outline" onClick={() => onRetry(write.id)}>
              Retry
            </Button>
            <Button size="xs" variant="ghost" onClick={() => onDismiss(write.id)}>
              Dismiss
            </Button>
          </AlertAction>
        </Alert>
      ))}
    </div>
  );
}
