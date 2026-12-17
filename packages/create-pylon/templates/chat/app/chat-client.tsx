"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { db, useSyncStatus } from "@pylonsync/react";
import { EnsureGuest, useAuth } from "@pylonsync/client";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Kbd } from "@/components/ui/kbd";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import {
  guestName,
  sortMessages,
  unreadCount,
  type ChatMember,
  type ChatMessage,
} from "@/lib/chat";
import { ChannelHeader } from "@/components/chat/channel-header";
import { ChatSidebar, type SidebarChannel } from "@/components/chat/chat-sidebar";
import { ChatSkeleton } from "@/components/chat/chat-skeleton";
import { Composer } from "@/components/chat/composer";
import { DeleteMessageDialog } from "@/components/chat/delete-message-dialog";
import { MessageList } from "@/components/chat/message-list";
import { RenameDialog } from "@/components/chat/rename-dialog";
import { TypingIndicator } from "@/components/chat/typing-indicator";
import { usePresence } from "./use-presence";
import { useLastSeen, usePageHidden } from "./use-unread";

interface Channel {
  id: string;
  slug: string;
  name: string;
  topic: string;
  position: number;
}

const WORKSPACE = "__APP_NAME__";

// `<EnsureGuest>` mints a guest session so anyone can chat with no sign-up.
// The server renders the skeleton; the live workspace mounts in the browser.
export function ChatRoom({ initialChannel }: { initialChannel?: string }) {
  return (
    <EnsureGuest fallback={<ChatSkeleton />}>
      <Workspace initialChannel={initialChannel} />
    </EnsureGuest>
  );
}

/** How long to wait for a guest session before offering a retry. */
const SESSION_TIMEOUT_MS = 10_000;

function Workspace({ initialChannel }: { initialChannel?: string }) {
  const { userId } = useAuth();
  const [stalled, setStalled] = useState(false);
  useEffect(() => {
    if (userId) return;
    const t = setTimeout(() => setStalled(true), SESSION_TIMEOUT_MS);
    return () => clearTimeout(t);
  }, [userId]);
  // The session resolves a moment after the guest token lands.
  if (!userId) {
    return (
      <ChatSkeleton
        message={stalled ? "Could not start a session. Check your connection." : null}
        onRetry={stalled ? () => window.location.reload() : undefined}
      />
    );
  }
  return <Chat selfId={userId} initialChannel={initialChannel} />;
}

function Chat({ selfId, initialChannel }: { selfId: string; initialChannel?: string }) {
  const { data: channelRows } = db.useQuery<Channel>("Channel");
  const { data: memberRows } = db.useQuery<ChatMember>("Member");
  const { data: messageRows } = db.useQuery<ChatMessage>("Message");
  const status = useSyncStatus();

  const [activeSlug, setActiveSlug] = useState(initialChannel || "general");
  const [renaming, setRenaming] = useState(false);
  const [joinError, setJoinError] = useState<string | null>(null);
  const [sendError, setSendError] = useState<string | null>(null);
  const hidden = usePageHidden();

  // Seeds the demo workspace on first boot and creates this guest's Member row.
  const [joinedAt, setJoinedAt] = useState<string | null>(null);
  useEffect(() => {
    db.fn<{ now: string }>("joinChat", {})
      .then((r) => setJoinedAt(r.now))
      .catch((e: unknown) => {
        setJoinError(e instanceof Error ? e.message : "Could not join the chat.");
      });
  }, [selfId]);

  const channels = useMemo(
    () => [...channelRows].sort((a, b) => a.position - b.position),
    [channelRows],
  );
  const channelIds = useMemo(() => channels.map((c) => c.id), [channels]);
  const active = channels.find((c) => c.slug === activeSlug) ?? channels[0];

  const members = useMemo(() => {
    const map = new Map<string, ChatMember>();
    for (const m of memberRows) map.set(m.userId, m);
    return map;
  }, [memberRows]);
  const self = members.get(selfId);

  const channelMessages = useMemo(
    () => (active ? sortMessages(messageRows.filter((m) => m.channelId === active.id)) : []),
    [messageRows, active],
  );

  const memberFor = useCallback(
    (userId: string): ChatMember =>
      members.get(userId) ?? { id: userId, userId, name: guestName(userId) },
    [members],
  );
  const { online, typingNames, onTyping, onStopTyping } = usePresence(selfId, active?.id, memberFor);

  // Unread marks advance only while the tab is visible.
  const lastSeen = useLastSeen(selfId, channelIds, joinedAt);
  const { mark } = lastSeen;
  const newestInActive = channelMessages[channelMessages.length - 1]?.createdAt;
  useEffect(() => {
    if (!active || !newestInActive) return;
    const markIfVisible = () => {
      if (document.visibilityState === "visible") mark(active.id, newestInActive);
    };
    markIfVisible();
    document.addEventListener("visibilitychange", markIfVisible);
    return () => document.removeEventListener("visibilitychange", markIfVisible);
  }, [active, newestInActive, mark]);

  const sidebarChannels: SidebarChannel[] = channels.map((c) => ({
    id: c.id,
    slug: c.slug,
    name: c.name,
    unread: unreadCount(messageRows, c.id, lastSeen.map[c.id], selfId),
  }));
  // The open channel counts too while the tab is in the background.
  const totalUnread = sidebarChannels.reduce(
    (n, c) => n + (c.id === active?.id && !hidden ? 0 : c.unread),
    0,
  );
  useEffect(() => {
    document.title = totalUnread > 0 ? `(${totalUnread}) ${WORKSPACE}` : WORKSPACE;
  }, [totalUnread]);

  function selectChannel(slug: string) {
    setActiveSlug(slug);
    const url =
      slug === "general"
        ? window.location.pathname
        : `${window.location.pathname}?c=${encodeURIComponent(slug)}`;
    window.history.replaceState(window.history.state, "", url);
  }

  function send(text: string) {
    if (!active) return;
    setSendError(null);
    // authorId is the caller's own id so the optimistic row shows the right
    // author at once; field.owner() on the server rejects any other value.
    // createdAt is left out: the server stamps it.
    db.insert("Message", { channelId: active.id, authorId: selfId, text }).catch(() => {
      setSendError("The message did not send. Check your connection and try again.");
    });
  }

  async function rename(name: string) {
    await db.fn("renameMember", { name });
    toast("Name changed", { description: `People now see you as ${name}.` });
  }

  // The message the delete dialog asks about. It lives here, not in the
  // row, so it stays when the row leaves the list.
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  // The dialog closes when the message is deleted elsewhere.
  const deleteOpen = deleteTarget !== null && messageRows.some((m) => m.id === deleteTarget);

  async function confirmDelete() {
    const id = deleteTarget;
    if (!id) return;
    // A server call: it resolves only after the server has deleted the row.
    await reportFailure("The message was not deleted", () => db.fn("deleteMessage", { messageId: id }));
    // Another message may be selected by now.
    setDeleteTarget((current) => (current === id ? null : current));
    toast("Message deleted");
  }

  if (!active) return <ChatSkeleton message={joinError} />;

  return (
    <SidebarProvider className="h-dvh min-h-0 overflow-hidden">
      <ChatSidebar
        workspace={WORKSPACE}
        channels={sidebarChannels}
        activeSlug={active.slug}
        onSelect={selectChannel}
        online={online}
        self={self}
        onRename={() => setRenaming(true)}
      />

      <SidebarInset className="min-w-0 overflow-hidden">
        <ChannelHeader
          name={active.name}
          topic={active.topic}
          reconnecting={status === "reconnecting" || status === "offline"}
          online={online}
          hasUnread={totalUnread > 0}
        />

        <MessageList
          key={active.id}
          channelName={active.name}
          channelTopic={active.topic}
          messages={channelMessages}
          members={members}
          selfId={selfId}
          onRequestDelete={setDeleteTarget}
        />

        <div className="shrink-0 px-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] sm:px-5">
          <div className="max-w-4xl">
            <TypingIndicator names={typingNames} />
            <Composer
              channelName={active.name}
              channelKey={active.id}
              onSend={send}
              onTyping={onTyping}
              onStopTyping={onStopTyping}
            />
            <p className="h-5 px-1 pt-1 text-[11.5px] text-muted-foreground" aria-live="polite">
              {sendError ?? joinError ?? (
                <span className="hidden items-center gap-1 sm:inline-flex">
                  <Kbd>Enter</Kbd> to send, <Kbd>Shift</Kbd>+<Kbd>Enter</Kbd> for a new line
                </span>
              )}
            </p>
          </div>
        </div>
      </SidebarInset>

      {self ? (
        <RenameDialog
          open={renaming}
          currentName={self.name}
          onOpenChange={setRenaming}
          onSave={rename}
        />
      ) : null}
      <DeleteMessageDialog
        open={deleteOpen}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null);
        }}
        onConfirm={confirmDelete}
      />
      <Toaster />
    </SidebarProvider>
  );
}
