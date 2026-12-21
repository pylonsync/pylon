"use client";

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type RefObject } from "react";
import { callFn, db, getSync, storageKey, useSyncStatus } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { ArrowDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { siteConfig } from "@/lib/site.config";
import { cleanTitle, isStaleStream, modelAllowedFor, sortMessages, type ConversationRow, type MessageRow } from "@/lib/chat";
import type { ProviderStatus } from "@/lib/provider";
import { cn } from "@/lib/utils";
import { ChatHeader } from "@/components/chat/chat-header";
import { ChatSidebar, type Account } from "@/components/chat/chat-sidebar";
import { ConversationDialogs, type ConversationTarget } from "@/components/chat/conversation-dialogs";
import type { ConversationAction } from "@/components/chat/conversation-menu";
import { Composer } from "@/components/chat/composer";
import { EmptyState } from "@/components/chat/empty-state";
import { SetupDialog } from "@/components/chat/setup-dialog";
import { Thread } from "@/components/chat/thread";
import { ExampleBar, Notice } from "@/components/chat/thread-notices";
import { RemoteReply } from "./remote-reply";
import { useStableCallback } from "./use-stable-callback";
import { useChatTurns } from "./use-chat-turns";
import { useThreadScroll } from "./use-thread-scroll";

// The chat app. This file and its hooks are the only code that talks to
// Pylon: live queries for conversations and messages, `streamFn("respond")`
// to send, and `resumeStream` to follow a reply that another tab started.
// Everything under components/chat receives plain props.

export interface ChatAppProps {
  initialConversationId: string | null;
  // From the SSR session: a signed-in account (not a guest) and its id.
  signedInUserId: string | null;
}

export function ChatApp(props: ChatAppProps) {
  // A visitor without a session gets a guest session before the app renders.
  return (
    <EnsureGuest fallback={<ShellSkeleton />}>
      <ChatShell {...props} />
    </EnsureGuest>
  );
}

const MODEL_KEY = "lumen:model";

function readStoredModel(isGuest: boolean): string {
  try {
    const v = window.localStorage.getItem(MODEL_KEY);
    if (modelAllowedFor(v, isGuest)) return v as string;
  } catch {
    /* storage blocked */
  }
  return siteConfig.chat.defaultModel;
}

function pathFor(id: string | null): string {
  return id ? `/c/${encodeURIComponent(id)}` : "/";
}

function idFromPath(pathname: string): string | null {
  const m = pathname.match(/^\/c\/([^/]+)\/?$/);
  if (!m) return null;
  try {
    return decodeURIComponent(m[1]);
  } catch {
    return null;
  }
}

function errorMessage(err: unknown, fallback: string): string {
  const message = (err as { message?: unknown } | null)?.message;
  return typeof message === "string" && message ? message : fallback;
}

function ChatShell({ initialConversationId, signedInUserId }: ChatAppProps) {
  const { chat } = siteConfig;

  const { data: conversations, loading: conversationsLoading } = db.useQuery<ConversationRow>("Conversation");
  const [currentId, setCurrentId] = useState<string | null>(initialConversationId);
  const { data: messageRows } = db.useQuery<MessageRow>("Message", {
    where: { conversationId: currentId ?? "__none__" },
  });
  const messages = useMemo(() => sortMessages(messageRows), [messageRows]);
  const current = conversations.find((c) => c.id === currentId) ?? null;

  const [provider, setProvider] = useState<ProviderStatus | null>(null);
  const [input, setInput] = useState("");
  const [model, setModel] = useState(chat.defaultModel);
  const [setupOpen, setSetupOpen] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  // The chat a rename or delete dialog is open for.
  const [target, setTarget] = useState<ConversationTarget | null>(null);
  // The new-chat screen shows the composer mid-page on wide screens and docked
  // at the bottom on narrow ones; each placement has its own textarea.
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const dockTextareaRef = useRef<HTMLTextAreaElement>(null);
  const syncStatus = useSyncStatus(getSync());

  function openConversation(id: string | null, mode: "push" | "replace" = "push") {
    setCurrentId(id);
    turns.setNotice(null);
    const path = pathFor(id);
    if (window.location.pathname !== path) {
      if (mode === "push") window.history.pushState(null, "", path);
      else window.history.replaceState(null, "", path);
    }
  }

  const turns = useChatTurns({ currentId, messages, model, openConversation, setInput });
  const { local, notice, setNotice, remoteText } = turns;

  /* ------------------------------ bootstrap ------------------------------ */

  useEffect(() => {
    setModel(readStoredModel(!signedInUserId));
    let cancelled = false;
    callFn<ProviderStatus>("assistantStatus")
      .then((s) => !cancelled && setProvider(s))
      .catch(() => !cancelled && setProvider({ configured: false, provider: null }));
    const t = setInterval(() => setNow(Date.now()), 60_000);
    return () => {
      cancelled = true;
      clearInterval(t);
    };
  }, []);

  // With no provider key, a visitor with an empty history gets the example
  // conversations from lib/examples.ts. The server re-checks both conditions.
  const seeded = useRef(false);
  useEffect(() => {
    if (seeded.current || signingOut || provider?.configured !== false) return;
    if (conversationsLoading || conversations.length > 0) return;
    seeded.current = true;
    void reportFailure("The example chats did not load", () => callFn("seedExamples")).catch(() => {});
  }, [provider, conversationsLoading, conversations.length]);

  // Keep the URL and the open conversation in step, including Back/Forward.
  useEffect(() => {
    const onPop = () => {
      setCurrentId(idFromPath(window.location.pathname));
      setNotice(null);
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, [setNotice]);

  // A conversation deleted in another tab closes here too.
  useEffect(() => {
    if (currentId && !conversationsLoading && conversations.length > 0 && !current && !local) {
      openConversation(null, "replace");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [currentId, current, conversationsLoading, conversations.length, local]);

  function newChat() {
    openConversation(null);
    setInput("");
    requestAnimationFrame(() => {
      const visible = [textareaRef.current, dockTextareaRef.current].find((el) => el && el.offsetParent !== null);
      visible?.focus();
    });
  }

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        newChat();
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  function changeModel(id: string) {
    setModel(id);
    try {
      window.localStorage.setItem(MODEL_KEY, id);
    } catch {
      /* storage blocked */
    }
  }

  async function renameConversation(id: string, title: string) {
    const t = cleanTitle(title);
    if (!t) throw new Error("Enter a title.");
    try {
      await callFn("renameConversation", { conversationId: id, title: t });
    } catch (err) {
      throw new Error(errorMessage(err, "The title did not save."));
    }
    toast("Chat renamed");
  }

  async function deleteConversation(id: string) {
    await reportFailure("The chat was not deleted", async () => {
      try {
        await callFn("deleteConversation", { conversationId: id });
      } catch (err) {
        throw new Error(errorMessage(err, "Try again."));
      }
    });
    if (id === currentId) openConversation(null, "replace");
    toast("Chat deleted");
  }

  /* ------------------------------ rendering ------------------------------ */

  const localHere = local && local.conversationId === currentId ? local : null;
  const streamingRow = messages.find((m) => m.role === "assistant" && m.status === "streaming" && !isStaleStream(m, now));
  const busy = Boolean(localHere) || Boolean(streamingRow);

  // The synced row is the source of truth for when a reply ends: finished,
  // failed, or stopped from another tab. This tab's turn ends when the row
  // leaves "streaming", without waiting for the stream connection to close.
  const localRow = localHere ? messages.find((m) => m.role === "assistant" && !localHere.knownIds.has(m.id)) : undefined;
  useEffect(() => {
    turns.settle(localRow?.status);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [localRow?.status, localRow]);

  const empty = !currentId || (messages.length === 0 && !localHere);
  const isExample = Boolean(current?.example);
  const examples = conversations.filter((c) => c.example);

  const { data: me } = db.useQueryOne<{ email?: string }>("User", signedInUserId ?? "__none__");
  const email = me?.email ?? null;
  const account = useMemo<Account>(
    () => (signedInUserId ? { kind: "user", email } : { kind: "guest" }),
    [signedInUserId, email],
  );

  // Stable props for the memoized sidebar.
  const selectConversation = useStableCallback((id: string) => openConversation(id));
  const startNewChat = useStableCallback(newChat);
  const requestAction = useCallback((action: ConversationAction, id: string) => setTarget({ action, id }), []);
  const goToSignIn = useCallback(
    () => window.location.assign(`/login?next=${encodeURIComponent(window.location.pathname)}`),
    [],
  );
  const startSignOut = useCallback(() => void signOut(), []);

  const contentKey = `${messages.length}:${messages[messages.length - 1]?.content.length ?? 0}:${localHere?.text.length ?? 0}`;
  const { scrollRef, onScroll, showJump, jumpToBottom } = useThreadScroll(currentId, empty, contentKey);

  const renderComposer = (ref: RefObject<HTMLTextAreaElement | null>, autoFocus = false) => (
    <Composer
      value={input}
      onChange={setInput}
      onSubmit={() => void turns.send(input)}
      onStop={() => void turns.stop()}
      busy={busy}
      placeholder={chat.inputPlaceholder}
      model={model}
      onModelChange={changeModel}
      isGuest={!signedInUserId}
      autoFocus={autoFocus}
      textareaRef={ref}
    />
  );

  const connection =
    syncStatus !== "connected" && syncStatus !== "connecting"
      ? syncStatus === "reconnecting"
        ? "Reconnecting"
        : "Offline"
      : null;

  return (
    <SidebarProvider className="h-dvh min-h-0 overflow-hidden" style={{ "--sidebar-width": "17rem" } as CSSProperties}>
      <ChatSidebar
        conversations={conversations}
        currentId={currentId}
        now={now}
        account={account}
        onSelect={selectConversation}
        onNew={startNewChat}
        onAction={requestAction}
        onSignIn={goToSignIn}
        onSignOut={startSignOut}
      />

      <SidebarInset className="relative min-h-0 min-w-0">
        <ChatHeader
          title={current?.title ?? null}
          isExample={isExample}
          connection={connection}
          provider={provider}
          model={model}
          onOpenSetup={() => setSetupOpen(true)}
          onNew={newChat}
        />

        <div ref={scrollRef} onScroll={onScroll} className="thread-scroll min-h-0 flex-1 overflow-y-auto">
          {empty ? (
            <EmptyState
              composer={renderComposer(textareaRef, true)}
              onPick={(p) => void turns.send(p)}
              providerConfigured={provider ? provider.configured : null}
              exampleCount={examples.length}
              onOpenExample={examples[0] ? () => openConversation(examples[0].id) : undefined}
            />
          ) : (
            <Thread
              messages={messages}
              now={now}
              local={localHere}
              busy={busy}
              isExample={isExample}
              providerConfigured={provider?.configured}
              onRegenerate={turns.regenerate}
              renderRemote={(row) => <RemoteReply row={row} textStore={remoteText.current} />}
            />
          )}
        </div>

        <div className={cn("composer-dock relative shrink-0 px-3 pb-3 sm:px-6 sm:pb-5", empty && "md:hidden")}>
          {showJump ? (
            <Button
              variant="outline"
              size="icon-lg"
              onClick={jumpToBottom}
              aria-label="Scroll to latest"
              className="absolute -top-12 left-1/2 -translate-x-1/2 rounded-full bg-card shadow-float"
            >
              <ArrowDown />
            </Button>
          ) : null}
          <div className="mx-auto w-full max-w-[46rem]">
            {notice ? <Notice text={notice} onDismiss={() => setNotice(null)} /> : null}
            {isExample && !empty ? (
              <ExampleBar onNew={newChat} />
            ) : (
              <>
                {renderComposer(empty ? dockTextareaRef : textareaRef)}
                <p className="mt-2 text-center text-[12px] text-muted-foreground">
                  {siteConfig.brand.name} can make mistakes. Check important information.
                </p>
              </>
            )}
          </div>
        </div>
        {empty && notice ? (
          <div className="hidden shrink-0 px-3 pb-4 md:block">
            <div className="mx-auto max-w-[46rem]">
              <Notice text={notice} onDismiss={() => setNotice(null)} />
            </div>
          </div>
        ) : null}
      </SidebarInset>

      <ConversationDialogs
        conversations={conversations}
        target={target}
        onTargetChange={setTarget}
        onRename={renameConversation}
        onDelete={deleteConversation}
      />
      <SetupDialog open={setupOpen} onOpenChange={setSetupOpen} />
      <Toaster />
    </SidebarProvider>
  );
}

// Set while signing out, so the emptied history does not start the example seed.
let signingOut = false;

async function signOut() {
  signingOut = true;
  try {
    await getSync().signOut();
  } catch {
    /* the session may already be gone */
  }
  try {
    window.localStorage.removeItem(storageKey("token"));
  } catch {
    /* storage blocked */
  }
  window.location.assign("/");
}

function ShellSkeleton() {
  return (
    <div className="flex h-dvh bg-background">
      <aside className="hidden w-[17rem] shrink-0 border-r bg-sidebar md:block" />
      <main className="flex-1" />
    </div>
  );
}
