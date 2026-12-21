import { Lock } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { PersonAvatar } from "@/components/person-avatar";
import { ReplyComposer } from "@/components/reply-composer";
import { relativeTime } from "@/lib/format";
import { cn } from "@/lib/utils";

export interface MessageRow {
  id: string;
  body: string;
  fromCustomer?: boolean | null;
  internal?: boolean | null;
  authorId?: string | null;
  createdAt?: string | null;
}

/**
 * The conversation, oldest first, with the reply box pinned at the bottom.
 *
 * An internal note has a dashed border and an "Internal note" badge, in the
 * thread and in the composer. A note sent to the customer by mistake is the
 * costly error in a helpdesk.
 */
export function Thread({
  messages,
  authorName,
  customerName,
  now,
  onSend,
}: {
  messages: MessageRow[];
  authorName: (id: string | null | undefined) => string | null;
  customerName: string | null;
  now?: number;
  onSend: (body: string, internal: boolean) => void | Promise<void>;
}) {
  const ordered = [...messages].sort((a, b) =>
    (a.createdAt ?? "").localeCompare(b.createdAt ?? ""),
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-4 md:px-6 md:py-5">
        {ordered.length === 0 ? (
          <p className="py-8 text-center text-xs text-muted-foreground">
            This ticket has no messages.
          </p>
        ) : (
          ordered.map((message) => (
            <ThreadMessage
              key={message.id}
              message={message}
              who={message.fromCustomer ? customerName : authorName(message.authorId)}
              now={now}
            />
          ))
        )}
      </div>
      <ReplyComposer onSend={onSend} />
    </div>
  );
}

function ThreadMessage({
  message,
  who,
  now,
}: {
  message: MessageRow;
  who: string | null;
  now?: number;
}) {
  return (
    <article
      className={cn(
        "rounded-lg border p-3 md:p-3.5",
        message.internal
          ? "border-dashed border-foreground/25 bg-muted/60"
          : message.fromCustomer
            ? "bg-surface-1"
            : "bg-card",
      )}
    >
      <div className="mb-1.5 flex items-center gap-2 text-xs text-muted-foreground">
        <PersonAvatar name={who ?? "?"} size="sm" />
        <span className="truncate font-medium text-foreground">{who ?? "Unknown"}</span>
        {message.internal ? (
          <Badge variant="outline">
            <Lock />
            Internal note
          </Badge>
        ) : null}
        <time className="ml-auto shrink-0" dateTime={message.createdAt ?? undefined}>
          {relativeTime(message.createdAt, now)}
        </time>
      </div>
      <p className="whitespace-pre-wrap text-sm leading-6 md:text-[13px]">{message.body}</p>
    </article>
  );
}
