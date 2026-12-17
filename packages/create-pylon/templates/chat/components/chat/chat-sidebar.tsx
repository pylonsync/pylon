"use client";

import { Hash } from "lucide-react";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuBadge,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@/components/ui/sidebar";
import { cn } from "@/lib/utils";
import type { ChatMember } from "@/lib/chat";
import { AccountMenu } from "./account-menu";
import { PersonAvatar } from "./person-avatar";

export interface SidebarChannel {
  id: string;
  slug: string;
  name: string;
  unread: number;
}

export interface ChatSidebarProps {
  workspace: string;
  channels: SidebarChannel[];
  activeSlug: string;
  onSelect: (slug: string) => void;
  online: ChatMember[];
  self: ChatMember | undefined;
  onRename: () => void;
}

/**
 * The workspace navigation: channels with unread counts, the people online,
 * and the guest's own name. On a phone the kit's `Sidebar` shows it in a
 * sheet, and choosing a channel closes the sheet.
 */
export function ChatSidebar({
  workspace,
  channels,
  activeSlug,
  onSelect,
  online,
  self,
  onRename,
}: ChatSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();

  return (
    <Sidebar className="[--avatar-ring:var(--sidebar)]">
      <SidebarHeader>
        <div className="flex h-10 items-center gap-2.5 px-2">
          <span
            aria-hidden
            className="inline-flex size-7 items-center justify-center rounded-lg bg-signal text-[13px] font-semibold text-signal-foreground"
          >
            {workspace.slice(0, 1).toUpperCase()}
          </span>
          <span className="truncate text-[15px] font-semibold tracking-tight">{workspace}</span>
        </div>
      </SidebarHeader>

      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupLabel className="text-sidebar-muted">Channels</SidebarGroupLabel>
          <SidebarGroupContent>
            <SidebarMenu aria-label="Channels">
              {channels.map((channel) => {
                const active = channel.slug === activeSlug;
                const unread = !active && channel.unread > 0;
                return (
                  <SidebarMenuItem key={channel.id}>
                    <SidebarMenuButton
                      isActive={active}
                      aria-current={active ? "page" : undefined}
                      onClick={() => {
                        onSelect(channel.slug);
                        if (isMobile) setOpenMobile(false);
                      }}
                      className={cn(
                        "text-[14px]",
                        unread ? "font-semibold text-sidebar-foreground" : "text-sidebar-muted-strong",
                      )}
                    >
                      <Hash className="opacity-60" />
                      <span>{channel.name}</span>
                      {/* The badge sits outside the button, so the button names the count. */}
                      {unread ? <span className="sr-only">, {channel.unread} unread</span> : null}
                    </SidebarMenuButton>
                    {unread ? (
                      <SidebarMenuBadge
                        aria-hidden
                        className="rounded-full bg-signal text-signal-foreground peer-hover/menu-button:text-signal-foreground"
                      >
                        {channel.unread > 99 ? "99+" : channel.unread}
                      </SidebarMenuBadge>
                    ) : null}
                  </SidebarMenuItem>
                );
              })}
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>

        <SidebarGroup>
          <SidebarGroupLabel className="text-sidebar-muted">
            Online <span className="ml-1 tabular-nums">{online.length}</span>
          </SidebarGroupLabel>
          <SidebarGroupContent>
            <ul className="flex flex-col gap-px" aria-label="People online">
              {online.map((member) => (
                <li
                  key={member.userId}
                  className="flex h-9 items-center gap-2.5 rounded-md px-2 text-[14px]"
                >
                  <PersonAvatar name={member.name} size="sm" online />
                  <span className="truncate text-sidebar-muted-strong">{member.name}</span>
                  {member.userId === self?.userId ? (
                    <span className="text-[12px] text-sidebar-muted">you</span>
                  ) : null}
                </li>
              ))}
            </ul>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>

      {self ? (
        <SidebarFooter className="border-t border-sidebar-border pb-[max(0.5rem,env(safe-area-inset-bottom))]">
          <SidebarMenu>
            <SidebarMenuItem>
              <AccountMenu name={self.name} onRename={onRename} />
            </SidebarMenuItem>
          </SidebarMenu>
        </SidebarFooter>
      ) : null}
    </Sidebar>
  );
}
