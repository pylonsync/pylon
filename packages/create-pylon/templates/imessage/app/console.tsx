"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { AppShell } from "@/components/app-shell";
import type { View } from "@/components/app-sidebar";
import { conversationHref } from "@/components/conversation-list";
import { ContactsView, type ContactRowView } from "@/components/contacts-view";
import { SetupView } from "@/components/setup-view";
import { DEFAULT_SETTINGS } from "@/lib/gate";
import { setupIssueCount, type SettingsView, type SetupStatus, type TransportStateView } from "@/lib/setup";
import { MessagesScreen, type ContactRow, type ConversationRow } from "./messages-screen";

interface SettingsRow extends Partial<SettingsView> {
  id: string;
  key: string;
}

function errorMessage(err: unknown): string {
  if (err && typeof err === "object" && "message" in err) return String((err as { message: unknown }).message);
  return "Something went wrong.";
}

/**
 * Calls a server function. A failure throws an `Error` with the server's
 * message, so a form can show it and `reportFailure` can put it in a toast.
 */
export type CallFn = <T = unknown>(fn: string, args: Record<string, unknown>) => Promise<T>;

export const call: CallFn = async <T,>(fn: string, args: Record<string, unknown>): Promise<T> => {
  try {
    return await callFn<T>(fn, args);
  } catch (err) {
    throw new Error(errorMessage(err));
  }
};

const STATUS_TOAST: Record<string, string> = {
  allowed: "Added to the allowlist",
  blocked: "Blocked",
  unknown: "Moved to Requests",
};

/**
 * The dashboard. It and `messages-screen.tsx` are the only modules that touch
 * `db` and `callFn`. Every `db.useQuery` is a live subscription: a text that
 * arrives through the webhook or the relay shows up without a reload, and so
 * does the assistant's reply.
 */
export function Console({ view, initialConversationId }: { view: View; initialConversationId: string | null }) {
  const { signOut } = useAuth();
  const { data: contacts } = db.useQuery<ContactRow>("Contact");
  const { data: conversations, loading } = db.useQuery<ConversationRow>("Conversation");
  const { data: settingsRows, synced: settingsLoaded } = db.useQuery<SettingsRow>("Settings");
  const { data: transportRows } = db.useQuery<TransportStateView & { id: string }>("TransportState");

  const [status, setStatus] = useState<SetupStatus | null>(null);
  const seeded = useRef(false);

  useEffect(() => {
    callFn<SetupStatus>("setupStatus", {}).then(setStatus, () => setStatus(null));
  }, []);

  // A fresh install gets the sample threads once, so the dashboard never opens empty.
  useEffect(() => {
    if (loading || seeded.current) return;
    seeded.current = true;
    if ((conversations ?? []).length > 0) return;
    reportFailure("The sample data did not load", () => call("seedDemo", {})).catch(() => {
      seeded.current = false;
    });
  }, [loading, conversations]);

  const setContactStatus = (contactId: string, next: string) =>
    void reportFailure("The status did not change", () => call("setContactStatus", { contactId, status: next }))
      .then(() => toast(STATUS_TOAST[next] ?? "Saved"))
      .catch(() => {});

  const settingsRow = (settingsRows ?? []).find((s) => s.key === "main");
  const settings: SettingsView = {
    ownerName: settingsRow?.ownerName ?? "",
    timezone: settingsRow?.timezone ?? DEFAULT_SETTINGS.timezone,
    unknownSenderPolicy: settingsRow?.unknownSenderPolicy ?? DEFAULT_SETTINGS.unknownSenderPolicy,
    unknownSenderReply: settingsRow?.unknownSenderReply ?? DEFAULT_SETTINGS.unknownSenderReply,
    rateLimitPerHour: settingsRow?.rateLimitPerHour ?? DEFAULT_SETTINGS.rateLimitPerHour,
    paused: Boolean(settingsRow?.paused),
  };
  const transport = (transportRows ?? []).find((t) => t.name === status?.transport) ?? null;
  const requests = (contacts ?? []).filter((c) => c.status === "unknown").length;

  const contactRows: ContactRowView[] = useMemo(() => {
    const conversationByContact = new Map((conversations ?? []).map((c) => [c.contactId, c.id] as const));
    return (contacts ?? [])
      .map((c) => {
        const conversationId = conversationByContact.get(c.id);
        return {
          id: c.id,
          name: c.displayName ?? null,
          handle: c.handle,
          status: (c.status ?? "unknown") as ContactRowView["status"],
          optedOut: Boolean(c.optedOut),
          lastMessageAt: c.lastMessageAt ?? null,
          demo: Boolean(c.demo),
          conversationHref: conversationId ? conversationHref(conversationId) : null,
        };
      })
      .sort((a, b) => ((a.lastMessageAt ?? "") < (b.lastMessageAt ?? "") ? 1 : -1));
  }, [contacts, conversations]);

  return (
    <AppShell
      sidebar={{
        view,
        counts: { setup: setupIssueCount(status), contacts: requests },
        onSignOut: () => {
          void signOut().finally(() => window.location.assign("/login"));
        },
      }}
    >
      {view === "contacts" ? (
        <ContactsView
          contacts={contactRows}
          onAdd={async (handle, name) => {
            // The dialog shows the error under the form.
            await call("saveContact", { handle, displayName: name, status: "allowed" });
            toast("Added to the allowlist", { description: name || handle });
          }}
          onStatus={setContactStatus}
        />
      ) : view === "setup" ? (
        <SetupView
          status={status}
          transport={transport}
          settings={settings}
          settingsLoaded={settingsLoaded}
          hasDemo={(conversations ?? []).some((c) => c.demo)}
          onSaveSettings={async (patch) => {
            // The sheet shows the error under the form.
            await call("updateSettings", { ...patch });
            toast("Settings saved");
          }}
          onClearDemo={async () => {
            await reportFailure("The sample data was not removed", () => call("clearDemo", {}));
            toast("Sample data removed");
          }}
        />
      ) : (
        <MessagesScreen
          initialConversationId={initialConversationId}
          contacts={contacts ?? []}
          conversations={conversations ?? []}
          loading={loading}
          status={status}
          settings={settings}
          onContactStatus={setContactStatus}
        />
      )}
    </AppShell>
  );
}
