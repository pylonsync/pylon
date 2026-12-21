import { CircleAlert } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import type { NoteRow } from "@/lib/notes";
import { describeWrite, fullText, sentText, type OutboxWrite } from "@/lib/outbox";
import { syncLabel, unsentLabel, type ConnectionStatus } from "@/lib/sync-label";


interface SyncStatusProps {
  status: ConnectionStatus;
  /** `navigator.onLine`. */
  online: boolean;
  /** Writes made on this device that the server does not have yet. */
  pending: OutboxWrite[];
  /** Writes the server refused. */
  failed: OutboxWrite[];
  /** The notes, to name the note of each refused write. */
  notes: NoteRow[];
  onRetry: (id: string) => void;
  onDiscard: (id: string) => void;
}

/**
 * The connection state ("Live", "Reconnecting…", "Offline") with a dot, and
 * the count of changes that are not on the server. A change the server
 * refused shows a button that lists it, with its note, and Retry and
 * Discard. A refused change stays in the list until the user picks one.
 */
export function SyncStatus({ status, online, pending, failed, notes, onRetry, onDiscard }: SyncStatusProps) {
  const { label, state } = syncLabel(status, online);
  const unsent = unsentLabel(pending.length);
  return (
    <div className="flex min-w-0 items-center gap-1">
      <p role="status" className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
        <span
          aria-hidden="true"
          data-state={state}
          className={cn(
            "size-2 shrink-0 rounded-full",
            state === "live" && "bg-foreground/70",
            state === "connecting" && "animate-pulse bg-muted-foreground/60",
            state === "offline" && "border border-muted-foreground",
          )}
        />
        <span className="truncate">
          {label}
          {unsent ? ` · ${unsent}` : null}
        </span>
      </p>
      {failed.length > 0 ? (
        <Popover>
          <PopoverTrigger render={<Button variant="ghost" size="xs" className="text-destructive" />}>
            <CircleAlert />
            {failed.length === 1 ? "1 change refused" : `${failed.length} changes refused`}
          </PopoverTrigger>
          <PopoverContent align="start" className="max-h-[var(--available-height)] w-80 overflow-y-auto">
            <PopoverHeader>
              <PopoverTitle>The server refused these changes</PopoverTitle>
              <PopoverDescription>
                Retry sends the change again and replaces later edits of the same field. Discard removes the
                change from this list. A note that is open in the editor keeps its text and saves it again.
              </PopoverDescription>
            </PopoverHeader>
            <ul className="flex flex-col gap-3">
              {failed.map((write) => (
                <li key={write.id} className="flex flex-col gap-1.5 border-t pt-3 text-sm">
                  <span className="line-clamp-2 font-medium [overflow-wrap:anywhere]">{describeWrite(write, notes)}</span>
                  {sentText(write) ? (
                    <span className="text-muted-foreground [overflow-wrap:anywhere]">{sentText(write)}</span>
                  ) : null}
                  {fullText(write) !== null ? (
                    <details className="text-muted-foreground">
                      <summary className="cursor-default">Show the full text</summary>
                      <p className="mt-1 whitespace-pre-wrap [overflow-wrap:anywhere]">{fullText(write)}</p>
                    </details>
                  ) : null}
                  <span className="text-muted-foreground [overflow-wrap:anywhere]">
                    {write.error ?? "No reason was given."}
                  </span>
                  <span className="flex gap-1.5">
                    <Button size="xs" variant="outline" onClick={() => onRetry(write.id)}>
                      Retry
                    </Button>
                    <Button size="xs" variant="ghost" onClick={() => onDiscard(write.id)}>
                      Discard
                    </Button>
                  </span>
                </li>
              ))}
            </ul>
          </PopoverContent>
        </Popover>
      ) : null}
    </div>
  );
}
