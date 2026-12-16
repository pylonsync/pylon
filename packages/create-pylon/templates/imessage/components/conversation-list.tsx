"use client";

import type { MouseEvent } from "react";
import { Link } from "@pylonsync/react";
import { Search } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Item, ItemContent, ItemMedia } from "@/components/ui/item";
import { PersonAvatar } from "@/components/person-avatar";
import { formatHandle } from "@/lib/handles";
import { listTime } from "@/lib/format";
import { cn } from "@/lib/utils";

export interface ConversationSummary {
  id: string;
  name: string | null;
  handle: string;
  preview: string;
  lastMessageAt: string | null;
  status: "allowed" | "blocked" | "unknown";
  thinking: boolean;
  needsAttention: boolean;
  demo: boolean;
}

/** The URL that opens one conversation. */
export function conversationHref(id: string): string {
  return `/?c=${encodeURIComponent(id)}`;
}

/**
 * The searchable list of threads, newest first. Each row is a link, so it
 * opens in a new tab too; a plain click selects it in place.
 */
export function ConversationList({
  conversations,
  selectedId,
  query,
  onQuery,
  onSelect,
}: {
  conversations: ConversationSummary[];
  selectedId: string | null;
  query: string;
  onQuery: (q: string) => void;
  onSelect: (id: string) => void;
}) {
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="px-3 pt-3 pb-2">
        <InputGroup className="bg-background">
          <InputGroupAddon>
            <Search />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            value={query}
            onChange={(e) => onQuery(e.target.value)}
            placeholder="Search"
            aria-label="Search conversations"
          />
        </InputGroup>
      </div>
      <nav className="min-h-0 flex-1 overflow-y-auto px-2 pb-3" aria-label="Conversations">
        {conversations.length === 0 ? (
          <p className="px-3 py-10 text-center text-[13px] text-muted-foreground">
            {query ? "No conversations match the search." : "No conversations yet. Texts show here when they arrive."}
          </p>
        ) : null}
        <ul className="flex flex-col gap-0.5">
          {conversations.map((c) => {
            const selected = c.id === selectedId;
            return (
              <li key={c.id}>
                <Item
                  size="sm"
                  className={cn(
                    "flex-nowrap rounded-[0.8rem] px-2.5 py-2 transition-[background-color] duration-300 ease-spring",
                    selected
                      ? "bg-bubble-out text-bubble-out-text [a]:hover:bg-bubble-out"
                      : "[a]:hover:bg-sidebar-accent",
                  )}
                  render={
                    <Link
                      href={conversationHref(c.id)}
                      aria-current={selected ? "page" : undefined}
                      onClick={(e: MouseEvent<HTMLAnchorElement>) => {
                        if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
                        e.preventDefault();
                        onSelect(c.id);
                      }}
                    />
                  }
                >
                  <ItemMedia>
                    <PersonAvatar name={c.name} handle={c.handle} />
                  </ItemMedia>
                  <ItemContent className="min-w-0 gap-0.5">
                    <span className="flex items-baseline justify-between gap-2">
                      <span className="truncate text-[14px] font-semibold tracking-[-0.01em]">
                        {c.name ?? formatHandle(c.handle)}
                      </span>
                      <span
                        className={cn(
                          "shrink-0 text-[12px] tabular-nums",
                          selected ? "text-bubble-out-text/80" : "text-muted-foreground",
                        )}
                      >
                        {listTime(c.lastMessageAt)}
                      </span>
                    </span>
                    <span
                      className={cn(
                        "line-clamp-2 text-[13px] leading-[1.3]",
                        selected ? "text-bubble-out-text/85" : "text-muted-foreground",
                      )}
                    >
                      {c.thinking ? "Writing a reply…" : c.preview}
                    </span>
                    <ConversationTags conversation={c} selected={selected} />
                  </ItemContent>
                </Item>
              </li>
            );
          })}
        </ul>
      </nav>
    </div>
  );
}

function ConversationTags({ conversation: c, selected }: { conversation: ConversationSummary; selected: boolean }) {
  const tags: { label: string; strong?: boolean }[] = [];
  if (c.status === "unknown") tags.push({ label: "Not on allowlist" });
  if (c.status === "blocked") tags.push({ label: "Blocked" });
  if (c.needsAttention) tags.push({ label: "Unanswered", strong: true });
  if (c.demo) tags.push({ label: "Sample" });
  if (tags.length === 0) return null;
  return (
    <span className="mt-1 flex flex-wrap gap-1.5">
      {tags.map((tag) => (
        <Badge
          key={tag.label}
          variant={selected ? "outline" : "secondary"}
          className={cn(
            "h-[18px] px-1.5 text-[11px]",
            selected && "border-bubble-out-text/40 text-bubble-out-text",
            !selected && (tag.strong ? "font-semibold text-foreground" : "text-muted-foreground"),
          )}
        >
          {tag.label}
        </Badge>
      ))}
    </span>
  );
}
