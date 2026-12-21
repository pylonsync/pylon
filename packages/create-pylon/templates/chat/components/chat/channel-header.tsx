"use client";

import { Badge } from "@/components/ui/badge";
import { SidebarTrigger, useSidebar } from "@/components/ui/sidebar";
import { cn } from "@/lib/utils";
import type { ChatMember } from "@/lib/chat";
import { PersonAvatar } from "./person-avatar";

/**
 * The bar above the messages: the channel name and topic, a notice while the
 * connection is down, and who is online. Below the `md` breakpoint, and at
 * any width while the sidebar is collapsed (Cmd+B), it also has the button
 * that opens the channel list, with a dot when another channel has unread
 * messages.
 */
export function ChannelHeader({
  name,
  topic,
  reconnecting,
  online,
  hasUnread,
}: {
  name: string;
  topic: string;
  reconnecting: boolean;
  online: ChatMember[];
  hasUnread: boolean;
}) {
  const { state } = useSidebar();
  return (
    <header className="flex h-14 shrink-0 items-center gap-2 border-b border-border/70 bg-background/85 px-2 backdrop-blur-md sm:px-4">
      <span className={cn("relative", state === "expanded" && "md:hidden")}>
        <SidebarTrigger aria-label="Open channels" className="size-9" />
        {hasUnread ? (
          <span
            aria-hidden
            className="pointer-events-none absolute top-1.5 right-1.5 size-2 rounded-full bg-signal ring-2 ring-background"
          />
        ) : null}
      </span>
      <div className="min-w-0 flex-1 pl-1">
        <h1 className="flex items-center gap-1 text-[16px] font-semibold tracking-tight">
          <span className="text-muted-foreground">#</span>
          <span className="truncate">{name}</span>
        </h1>
        <p className="hidden truncate text-[12.5px] text-muted-foreground sm:block">{topic}</p>
      </div>
      {reconnecting ? (
        <Badge variant="outline" className="h-6 text-muted-foreground">
          <span aria-hidden className="size-1.5 rounded-full bg-amber-500" />
          Reconnecting
        </Badge>
      ) : null}
      <OnlineStack online={online} />
    </header>
  );
}

function OnlineStack({ online }: { online: ChatMember[] }) {
  const shown = online.slice(0, 4);
  return (
    <div className="flex shrink-0 items-center gap-2 pl-2" aria-label={`${online.length} online`}>
      <div className="flex -space-x-1.5 max-[380px]:hidden">
        {shown.map((member) => (
          <PersonAvatar key={member.userId} name={member.name} size="sm" className="ring-2 ring-background" />
        ))}
      </div>
      <span className="flex items-center gap-1.5 text-[13px] text-muted-foreground tabular-nums">
        <span aria-hidden className="size-1.5 rounded-full bg-online" />
        {online.length} online
      </span>
    </div>
  );
}
