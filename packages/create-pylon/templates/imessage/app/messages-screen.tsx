"use client";

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { db } from "@pylonsync/react";
import { MessageCircle } from "lucide-react";
import { toast } from "@/components/ui/toast";
import { ContactDetailsSheet } from "@/components/contact-details-sheet";
import { ContactPanel, type ContactStatus, type PanelRun } from "@/components/contact-panel";
import { ConversationList, conversationHref, type ConversationSummary } from "@/components/conversation-list";
import { EmptyState } from "@/components/empty-state";
import { PageHeader } from "@/components/page-header";
import { RenameContactDialog } from "@/components/rename-contact-dialog";
import { Thread, type Notice } from "@/components/thread";
import { conversationActivity, runBelongsTo, type AgentMessageRow, type AgentRunRow } from "@/lib/activity";
import type { ThreadMessage } from "@/lib/format";
import { formatHandle } from "@/lib/handles";
import type { SettingsView, SetupStatus } from "@/lib/setup";
import { cn } from "@/lib/utils";
import { reportFailure } from "@/lib/report-failure";
import { call } from "./console";

export interface ContactRow {
  id: string;
  handle: string;
  displayName?: string | null;
  status: string;
  optedOut?: boolean | null;
  lastMessageAt?: string | null;
  demo?: boolean | null;
}
export interface ConversationRow {
  id: string;
  contactId: string;
  handle: string;
  lastMessageAt?: string | null;
  lastPreview?: string | null;
  agentRunId?: string | null;
  turnState?: string | null;
  lastError?: string | null;
  demo?: boolean | null;
}
interface MessageRow extends ThreadMessage {
  conversationId: string;
}
interface NoteRow {
  id: string;
  contactId: string;
  text: string;
  createdAt: string;
}
interface ReminderRow {
  id: string;
  contactId: string;
  text: string;
  dueAt: string;
  status: string;
}

const UNANSWERED = new Set(["awaiting_setup", "failed", "rate_limited"]);

/** Why the open thread gets no reply, if it gets none. */
function noticeFor(
  status: SetupStatus | null,
  settings: SettingsView,
  contact: ContactRow,
  conversation: ConversationRow,
  unanswered: number,
): Notice | null {
  if (status && !status.transport) {
    return { tone: "warn", title: "No transport", body: "Set IMESSAGE_TRANSPORT to sendblue or relay. See Setup." };
  }
  if (status && !status.provider.configured && contact.status === "allowed") {
    return {
      tone: "warn",
      title: "Replies are off",
      body: "No model key is set, so new texts wait here with no answer. Add ANTHROPIC_API_KEY to the server environment, then answer them from the contact details.",
    };
  }
  if (settings.paused && contact.status === "allowed") {
    return { tone: "muted", title: "Assistant paused", body: "Texts are stored. Turn replies back on in Setup." };
  }
  if (conversation.lastError && unanswered > 0) {
    return { tone: "warn", title: "Last reply failed", body: conversation.lastError };
  }
  return null;
}

/**
 * The Messages view: the conversation list, the open thread, and the
 * contact details. Details sit beside the thread from the `xl` breakpoint
 * and open in a sheet below it. A phone shows the list or the thread.
 */
export function MessagesScreen({
  initialConversationId,
  contacts,
  conversations,
  loading,
  status,
  settings,
  onContactStatus,
}: {
  initialConversationId: string | null;
  contacts: ContactRow[];
  conversations: ConversationRow[];
  loading: boolean;
  status: SetupStatus | null;
  settings: SettingsView;
  onContactStatus: (contactId: string, status: string) => void;
}) {
  const { data: messages } = db.useQuery<MessageRow>("Message");
  const { data: notes } = db.useQuery<NoteRow>("Note");
  const { data: reminders } = db.useQuery<ReminderRow>("Reminder");
  const { data: runs } = db.useQuery<AgentRunRow>("AgentRun");
  const { data: agentMessages } = db.useQuery<AgentMessageRow>("AgentMessage");

  const [selectedId, setSelectedId] = useState<string | null>(initialConversationId);
  const [query, setQuery] = useState("");
  const [detailsOpen, setDetailsOpen] = useState(false);
  // The contact the rename dialog is open for. It lives here, outside both
  // copies of the contact panel, so a resize that closes the sheet keeps it.
  const [renameFor, setRenameFor] = useState<string | null>(null);

  const contactById = useMemo(() => new Map(contacts.map((c) => [c.id, c] as const)), [contacts]);

  const summaries: ConversationSummary[] = useMemo(() => {
    const unansweredByConversation = new Map<string, number>();
    for (const m of messages ?? []) {
      if (m.direction === "in" && UNANSWERED.has(m.status)) {
        unansweredByConversation.set(m.conversationId, (unansweredByConversation.get(m.conversationId) ?? 0) + 1);
      }
    }
    const q = query.trim().toLowerCase();
    return conversations
      .map((c) => {
        const contact = contactById.get(c.contactId);
        const contactStatus = (contact?.status ?? "unknown") as ConversationSummary["status"];
        return {
          id: c.id,
          name: contact?.displayName ?? null,
          handle: c.handle,
          preview: c.lastPreview ?? "",
          lastMessageAt: c.lastMessageAt ?? null,
          status: contactStatus,
          thinking: c.turnState === "running",
          needsAttention: contactStatus === "allowed" && (unansweredByConversation.get(c.id) ?? 0) > 0,
          demo: Boolean(c.demo),
        };
      })
      .filter(
        (c) =>
          !q || (c.name ?? "").toLowerCase().includes(q) || c.handle.includes(q) || c.preview.toLowerCase().includes(q),
      )
      .sort((a, b) => ((a.lastMessageAt ?? "") < (b.lastMessageAt ?? "") ? 1 : -1));
  }, [conversations, contactById, messages, query]);

  // Desktop opens the newest conversation; phones start on the list.
  useEffect(() => {
    if (selectedId || summaries.length === 0) return;
    if (window.matchMedia("(min-width: 768px)").matches) setSelectedId(summaries[0].id);
  }, [selectedId, summaries]);

  function select(id: string | null) {
    setSelectedId(id);
    setDetailsOpen(false);
    // Keep the URL shareable without a navigation round trip.
    window.history.replaceState(null, "", id ? conversationHref(id) : "/");
  }

  const conversation = conversations.find((c) => c.id === selectedId) ?? null;
  const contact = conversation ? contactById.get(conversation.contactId) : undefined;
  const threadMessages = conversation ? (messages ?? []).filter((m) => m.conversationId === conversation.id) : [];
  const unanswered = threadMessages.filter((m) => m.direction === "in" && UNANSWERED.has(m.status)).length;

  let panel: ReactNode = null;
  if (conversation && contact) {
    const runRow = (runs ?? []).find((r) => runBelongsTo(r, conversation));
    const panelRun: PanelRun | null = runRow
      ? { status: runRow.status, steps: Number(runRow.steps) || 0, updatedAt: runRow.updatedAt, error: runRow.error ?? null }
      : null;
    panel = (
      <ContactPanel
        name={contact.displayName ?? null}
        handle={contact.handle}
        status={(contact.status ?? "unknown") as ContactStatus}
        optedOut={Boolean(contact.optedOut)}
        unanswered={unanswered}
        notes={(notes ?? []).filter((n) => n.contactId === contact.id).sort((a, b) => (a.createdAt < b.createdAt ? 1 : -1))}
        reminders={(reminders ?? [])
          .filter((r) => r.contactId === contact.id && r.status !== "cancelled")
          .sort((a, b) => (a.dueAt < b.dueAt ? -1 : 1))}
        run={panelRun}
        activity={conversationActivity(conversation, runs ?? [], agentMessages ?? [])}
        onStatus={(s) => onContactStatus(contact.id, s)}
        onRequestRename={() => setRenameFor(contact.id)}
        onAnswerNow={() =>
          void reportFailure("The assistant did not start", () =>
            call<{ requeued: number }>("answerNow", { conversationId: conversation.id }),
          )
            .then((r) => toast(r.requeued > 0 ? "The assistant is answering" : "No texts are waiting for a reply"))
            .catch(() => {})
        }
        onDeleteNote={async (id) => {
          await reportFailure("The note was not deleted", () => call("deleteNote", { noteId: id }));
          toast("Note deleted");
        }}
        onCancelReminder={async (id) => {
          await reportFailure("The reminder was not cancelled", () => call("cancelReminder", { reminderId: id }));
          toast("Reminder cancelled");
        }}
      />
    );
  }

  return (
    <div className="flex h-full min-h-0">
      <div
        className={cn(
          "h-full min-h-0 w-full flex-col border-r bg-rail/50 md:flex md:w-[320px] md:shrink-0",
          conversation ? "hidden" : "flex",
        )}
      >
        <PageHeader title="Messages" description={`${summaries.length} ${summaries.length === 1 ? "thread" : "threads"}`} />
        <ConversationList
          conversations={summaries}
          selectedId={selectedId}
          query={query}
          onQuery={setQuery}
          onSelect={select}
        />
      </div>
      {conversation && contact ? (
        <>
          <div className="h-full min-h-0 min-w-0 flex-1">
            <Thread
              key={conversation.id}
              contact={{
                name: contact.displayName ?? null,
                handle: contact.handle,
                status: (contact.status ?? "unknown") as ContactStatus,
                optedOut: Boolean(contact.optedOut),
              }}
              messages={threadMessages}
              thinking={conversation.turnState === "running"}
              notice={noticeFor(status, settings, contact, conversation, unanswered)}
              demo={Boolean(conversation.demo)}
              onBack={() => select(null)}
              onOpenDetails={() => setDetailsOpen(true)}
              onSend={async (text) => {
                // The composer shows the error under the field.
                await call("sendOwnerMessage", { conversationId: conversation.id, text });
              }}
            />
          </div>
          <aside className="hidden h-full w-[300px] shrink-0 overflow-y-auto border-l bg-rail/60 xl:block" aria-label="Contact details">
            {panel}
          </aside>
          <RenameContactDialog
            key={contact.id}
            open={renameFor === contact.id}
            onOpenChange={(open) => {
              if (!open) setRenameFor((current) => (current === contact.id ? null : current));
            }}
            currentName={contact.displayName ?? ""}
            handle={contact.handle}
            onSave={async (name) => {
              await reportFailure("The name was not saved", () =>
                call("saveContact", { handle: contact.handle, displayName: name, status: contact.status }),
              );
              toast("Name saved");
            }}
          />
          <ContactDetailsSheet
            open={detailsOpen}
            onOpenChange={setDetailsOpen}
            description={`${contact.displayName ?? formatHandle(contact.handle)}: allowlist status, notes, and reminders.`}
          >
            {panel}
          </ContactDetailsSheet>
        </>
      ) : (
        <div className="hidden flex-1 items-center justify-center bg-background md:flex">
          <EmptyState
            icon={<MessageCircle />}
            title={loading ? "Loading conversations" : summaries.length ? "No conversation open" : "No conversations yet"}
            description={
              loading ? undefined : summaries.length ? "Choose a conversation from the list." : "Texts show here when they arrive."
            }
          />
        </div>
      )}
    </div>
  );
}
