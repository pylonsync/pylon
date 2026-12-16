"use client";

import { useEffect, useLayoutEffect, useRef, type CSSProperties, type ReactNode } from "react";
import { ChevronLeft, PanelRight, TriangleAlert } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { PersonAvatar } from "@/components/person-avatar";
import { ThreadComposer } from "@/components/thread-composer";
import { buildThread, type ThreadMessage } from "@/lib/format";
import { formatHandle } from "@/lib/handles";
import { cn } from "@/lib/utils";

export interface ThreadContact {
  name: string | null;
  handle: string;
  status: "allowed" | "blocked" | "unknown";
  optedOut: boolean;
}

export interface Notice {
  tone: "warn" | "muted";
  title: string;
  body: ReactNode;
}

/**
 * One conversation: the header, a notice when replies are off, the bubbles,
 * and the composer. The assistant's replies are blue; texts the owner sends
 * from here are green.
 */
export function Thread({
  contact,
  messages,
  thinking,
  notice,
  demo,
  onBack,
  onOpenDetails,
  onSend,
}: {
  contact: ThreadContact;
  messages: ThreadMessage[];
  thinking: boolean;
  notice: Notice | null;
  demo: boolean;
  /** Shown on a phone, where the list and the thread do not fit side by side. */
  onBack?: () => void;
  /** Shown below the `xl` breakpoint, where the details panel is in a sheet. */
  onOpenDetails?: () => void;
  onSend: (text: string) => Promise<void>;
}) {
  const items = buildThread(messages);
  const scroller = useRef<HTMLDivElement>(null);
  // Bubbles present on first render do not animate; new ones do.
  const seen = useRef<Set<string> | null>(null);
  if (seen.current === null) seen.current = new Set(messages.map((m) => m.id));

  useLayoutEffect(() => {
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages.length, thinking]);

  useEffect(() => {
    for (const m of messages) seen.current?.add(m.id);
  });

  const title = contact.name ?? formatHandle(contact.handle);
  const statusLabel =
    contact.status === "allowed" ? "Assistant replies" : contact.status === "blocked" ? "Blocked" : "Not on allowlist";

  return (
    <section className="flex h-full min-h-0 flex-col bg-background" aria-label={`Conversation with ${title}`}>
      <header className="flex h-14 shrink-0 items-center gap-2 border-b px-3 md:px-5">
        {onBack ? (
          <Button
            variant="ghost"
            size="icon"
            onClick={onBack}
            className="-ml-1 text-bubble-out md:hidden"
            aria-label="Back to conversations"
          >
            <ChevronLeft className="size-6" />
          </Button>
        ) : null}
        <PersonAvatar name={contact.name} handle={contact.handle} size="sm" />
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-[15px] font-semibold tracking-[-0.01em]">{title}</h2>
          <p className="truncate text-[12px] text-muted-foreground">
            {contact.name ? formatHandle(contact.handle) : "iMessage"} · {statusLabel}
            {demo ? " · Sample conversation" : ""}
          </p>
        </div>
        {onOpenDetails ? (
          <Button
            variant="ghost"
            size="icon"
            onClick={onOpenDetails}
            className="text-muted-foreground xl:hidden"
            aria-label="Contact details"
          >
            <PanelRight />
          </Button>
        ) : null}
      </header>

      {notice ? (
        <Alert className={cn("mx-3 mt-3 w-auto md:mx-5", notice.tone === "muted" && "bg-muted")}>
          {notice.tone === "warn" ? <TriangleAlert /> : null}
          <AlertTitle>{notice.title}</AlertTitle>
          <AlertDescription>{notice.body}</AlertDescription>
        </Alert>
      ) : null}

      <div ref={scroller} className="min-h-0 flex-1 overflow-y-auto px-4 pt-2 pb-4 md:px-6">
        <ol className="mx-auto flex max-w-[720px] flex-col">
          {items.map(({ message, separator, tail, caption, captionTone }) => {
            const out = message.direction === "out";
            const fresh = !seen.current?.has(message.id);
            return (
              <li key={message.id} className="flex flex-col">
                {separator ? (
                  <p className="mt-4 mb-2 text-center text-[11px] font-medium text-muted-foreground">{separator}</p>
                ) : null}
                <div className={cn("flex", out ? "justify-end pl-12" : "justify-start pr-12", tail ? "mb-1.5" : "mb-[3px]")}>
                  <p
                    className={cn(
                      "bubble max-w-[min(34rem,78%)] text-[15px]",
                      out ? "bubble-out bg-bubble-out text-bubble-out-text" : "bubble-in bg-bubble-in text-bubble-in-text",
                      tail && "bubble-tail",
                      message.kind === "owner" && "bg-owner",
                      message.status === "failed" && out && "opacity-60",
                      fresh && "bubble-enter",
                    )}
                    style={
                      message.kind === "owner" && tail
                        ? ({ "--bubble-out": "var(--owner)" } as CSSProperties)
                        : undefined
                    }
                  >
                    {message.text}
                  </p>
                </div>
                {caption ? (
                  <p
                    className={cn(
                      "-mt-0.5 mb-2 max-w-[80%] text-[11px] leading-snug",
                      out ? "self-end text-right" : "self-start",
                      captionTone === "error"
                        ? "text-destructive"
                        : captionTone === "warn"
                          ? "text-warn"
                          : "text-muted-foreground",
                    )}
                  >
                    {caption}
                  </p>
                ) : null}
              </li>
            );
          })}
          {thinking ? (
            <li className="mb-1.5 flex justify-end pl-12" aria-label="The assistant is writing a reply">
              <span className="bubble bubble-out bubble-tail flex items-center gap-1 bg-bubble-out px-3.5 py-3">
                {[0, 1, 2].map((i) => (
                  <span
                    key={i}
                    className="typing-dot size-[7px] rounded-full bg-bubble-out-text"
                    style={{ animationDelay: `${i * 150}ms` }}
                  />
                ))}
              </span>
            </li>
          ) : null}
        </ol>
      </div>

      <ThreadComposer
        name={contact.name?.split(" ")[0] ?? formatHandle(contact.handle)}
        disabled={contact.optedOut}
        onSend={onSend}
      />
    </section>
  );
}
