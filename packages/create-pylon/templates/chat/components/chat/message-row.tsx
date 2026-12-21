"use client";

import { memo } from "react";
import { MoreHorizontal, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";
import { dayLabel, timeLabel, type ChatMessage } from "@/lib/chat";
import { PersonAvatar } from "./person-avatar";

export interface MessageRowProps {
  message: ChatMessage;
  /** The first row of a group shows the avatar, name, and time. */
  head: boolean;
  name: string;
  isSelf: boolean;
  animate: boolean;
  /**
   * Asks to delete the message. The parent shows the confirm dialog, so the
   * dialog stays when the row leaves the list. Pass a stable function.
   */
  onRequestDelete: (id: string) => void;
}

/**
 * One message. The author's own sent messages have a menu with Delete.
 * Memoized: a presence or typing update re-renders the list, not each row.
 */
export const MessageRow = memo(function MessageRow({
  message,
  head,
  name,
  isSelf,
  animate,
  onRequestDelete,
}: MessageRowProps) {
  const pending = !message.createdAt;
  return (
    <div
      className={cn(
        "group/msg relative flex gap-3 rounded-lg px-2 py-0.5 transition-colors duration-150 hover:bg-hover sm:px-3",
        head ? "pt-1.5" : "",
        animate && "animate-message-in",
      )}
    >
      <div className="w-9 shrink-0">
        {head ? (
          <PersonAvatar name={name} size="lg" className="mt-0.5 size-9" />
        ) : message.createdAt ? (
          <time
            dateTime={message.createdAt}
            className="block pt-[3px] text-right font-mono text-[10.5px] leading-[22px] text-muted-foreground opacity-0 transition-opacity duration-150 group-hover/msg:opacity-100"
          >
            {timeLabel(message.createdAt).replace(/\s?[AP]M$/i, "")}
          </time>
        ) : null}
      </div>
      <div className="min-w-0 flex-1">
        {head ? (
          <div className="flex items-baseline gap-2">
            <span className="truncate text-[15px] font-semibold text-foreground">{name}</span>
            {isSelf ? <span className="shrink-0 text-[12px] text-muted-foreground">you</span> : null}
            {message.createdAt ? (
              <time
                dateTime={message.createdAt}
                title={new Date(message.createdAt).toLocaleString()}
                className="shrink-0 font-mono text-[11px] text-muted-foreground"
              >
                {timeLabel(message.createdAt)}
              </time>
            ) : null}
          </div>
        ) : null}
        <p
          className={cn(
            "text-[15px] leading-[22px] whitespace-pre-wrap text-foreground/90 [overflow-wrap:anywhere] transition-opacity duration-200",
            pending && "opacity-55",
          )}
        >
          {message.text}
          {pending ? (
            <span className="ml-2 align-middle font-mono text-[10.5px] text-muted-foreground">
              Sending
            </span>
          ) : null}
        </p>
      </div>
      {isSelf && !pending ? <MessageActions onDelete={() => onRequestDelete(message.id)} /> : null}
    </div>
  );
});

/** The menu on your own message. */
function MessageActions({ onDelete }: { onDelete: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button
            variant="outline"
            size="icon-sm"
            aria-label="Message actions"
            className="message-action absolute top-1 right-2 bg-card shadow-xs"
          />
        }
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        <DropdownMenuItem variant="destructive" onSelect={onDelete}>
          <Trash2 />
          Delete message
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** "This is the start of #general", above the first message. */
export function ChannelIntro({ name, topic, empty }: { name: string; topic: string; empty: boolean }) {
  return (
    <div className="mb-8 px-2 sm:px-3">
      <div className="mb-3 inline-flex size-11 items-center justify-center rounded-xl bg-muted text-xl font-medium text-muted-foreground">
        #
      </div>
      <h2 className="text-[22px] font-semibold tracking-tight text-foreground">
        This is the start of #{name}
      </h2>
      <p className="mt-1 text-[15px] text-muted-foreground">
        {empty ? `${topic}. Send the first message.` : topic}
      </p>
    </div>
  );
}

/** The day line between messages from different days. */
export function DayDivider({ iso }: { iso: string }) {
  return (
    <div className="relative mt-6 mb-2 flex items-center justify-center" role="separator">
      <span aria-hidden className="absolute inset-x-2 top-1/2 h-px bg-border sm:inset-x-3" />
      <span className="relative rounded-full bg-background px-3 py-0.5 text-[12px] font-medium text-muted-foreground ring-1 ring-border">
        {dayLabel(iso)}
      </span>
    </div>
  );
}
