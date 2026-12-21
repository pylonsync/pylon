"use client";

import { memo, useMemo, useState } from "react";
import { SquarePen } from "lucide-react";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInput,
  SidebarMenu,
  SidebarMenuBadge,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@/components/ui/sidebar";
import { siteConfig } from "@/lib/site.config";
import { groupConversations, type ConversationRow } from "@/lib/chat";
import { AccountFooter, type Account } from "./account-footer";
import { BrandMark } from "./brand-mark";
import { ConversationMenu, type ConversationAction } from "./conversation-menu";

export type { Account } from "./account-footer";

export interface ChatSidebarProps {
  conversations: ConversationRow[];
  currentId: string | null;
  now: number;
  account: Account;
  onSelect: (id: string) => void;
  onNew: () => void;
  // Asks the parent to open the rename or delete dialog for a chat.
  onAction: (action: ConversationAction, id: string) => void;
  onSignIn: () => void;
  onSignOut: () => void;
}

/**
 * The chat list: new chat, search, conversations grouped by date, and the
 * account. Below the md breakpoint the kit shows it in a sheet; choosing a
 * chat closes the sheet.
 *
 * Memoized: pass stable props, so a streamed token or a keystroke in the
 * composer does not re-render the whole list.
 */
export const ChatSidebar = memo(function ChatSidebar({
  conversations,
  currentId,
  now,
  account,
  onSelect,
  onNew,
  onAction,
  onSignIn,
  onSignOut,
}: ChatSidebarProps) {
  const { setOpenMobile } = useSidebar();
  const [filter, setFilter] = useState("");
  const groups = useMemo(() => {
    const f = filter.trim().toLowerCase();
    const rows = f ? conversations.filter((c) => c.title.toLowerCase().includes(f)) : conversations;
    return groupConversations(rows, now);
  }, [conversations, filter, now]);

  const startNew = () => {
    setOpenMobile(false);
    onNew();
  };

  return (
    <Sidebar collapsible="offcanvas">
      <SidebarHeader>
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton size="lg" onClick={startNew} className="gap-2.5">
              <BrandMark size={26} className="shrink-0" />
              <span className="text-[15.5px] font-semibold tracking-[-0.015em]">{siteConfig.brand.name}</span>
            </SidebarMenuButton>
          </SidebarMenuItem>
          <SidebarMenuItem>
            <SidebarMenuButton onClick={startNew} className="font-medium">
              <SquarePen />
              <span>New chat</span>
              <KbdGroup className="ml-auto max-md:hidden">
                <Kbd>⌘</Kbd>
                <Kbd>⇧</Kbd>
                <Kbd>O</Kbd>
              </KbdGroup>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
        <SidebarInput
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Search chats"
          aria-label="Search chats"
          className="mt-1"
        />
      </SidebarHeader>

      <SidebarContent aria-label="Conversations" role="navigation">
        {groups.length === 0 ? (
          <p className="px-4 py-6 text-[13px] leading-relaxed text-muted-foreground">
            {filter ? "No chats match the search." : "Your chats show here."}
          </p>
        ) : (
          groups.map((g) => (
            <SidebarGroup key={g.label} className="py-1">
              <SidebarGroupLabel>{g.label}</SidebarGroupLabel>
              <SidebarGroupContent>
                <SidebarMenu>
                  {g.items.map((c) => (
                    <SidebarMenuItem key={c.id}>
                      <SidebarMenuButton
                        isActive={c.id === currentId}
                        aria-current={c.id === currentId ? "page" : undefined}
                        title={c.title}
                        className={c.example ? "group-has-data-[sidebar=menu-action]/menu-item:pr-24" : undefined}
                        onClick={() => {
                          setOpenMobile(false);
                          onSelect(c.id);
                        }}
                      >
                        <span className="truncate">{c.title || "New chat"}</span>
                      </SidebarMenuButton>
                      {c.example ? (
                        <SidebarMenuBadge className="right-8 font-normal text-muted-foreground">Example</SidebarMenuBadge>
                      ) : null}
                      <ConversationMenu title={c.title} onAction={(action) => onAction(action, c.id)} />
                    </SidebarMenuItem>
                  ))}
                </SidebarMenu>
              </SidebarGroupContent>
            </SidebarGroup>
          ))
        )}
      </SidebarContent>

      <AccountFooter account={account} onSignIn={onSignIn} onSignOut={onSignOut} />
    </Sidebar>
  );
});
