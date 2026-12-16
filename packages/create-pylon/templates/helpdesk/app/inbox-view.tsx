"use client";

import { useEffect, useState } from "react";
import { callFn, useRouter } from "@pylonsync/react";
import { Inbox, Plus, UserX } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { Toggle } from "@/components/ui/toggle";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { TicketTable } from "@/components/ticket-table";
import { NewTicketDialog } from "@/components/new-ticket-dialog";
import { FilterTabs } from "@/components/filter-tabs";
import {
  DEFAULT_INBOX_TAB,
  INBOX_TABS,
  applyFilter,
  inboxCount,
  inboxFilter,
} from "@/lib/tickets";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type WorkspaceData } from "./workspace";

export function InboxView({
  openNew,
  initialFilter,
}: {
  openNew?: boolean;
  initialFilter?: string;
}) {
  return (
    <RequireAuth>
      <Workspace pathname="/">
        {(data) => <InboxPage data={data} openNew={openNew} initialFilter={initialFilter} />}
      </Workspace>
    </RequireAuth>
  );
}

function InboxPage({
  data,
  openNew,
  initialFilter,
}: {
  data: WorkspaceData;
  openNew?: boolean;
  initialFilter?: string;
}) {
  const router = useRouter();
  const [dialogOpen, setDialogOpen] = useState(Boolean(openNew));
  const [tab, setTab] = useState<string>(DEFAULT_INBOX_TAB);
  const [unassigned, setUnassigned] = useState(initialFilter === "unassigned");

  // ⌘K "Unassigned open tickets" navigates here with ?filter=unassigned while
  // the inbox may already be mounted.
  useEffect(() => {
    if (initialFilter === "unassigned") {
      setTab(DEFAULT_INBOX_TAB);
      setUnassigned(true);
    }
  }, [initialFilter]);

  useEffect(() => {
    if (openNew) setDialogOpen(true);
  }, [openNew]);

  // "c" opens a new ticket. It does nothing while you type.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);
      if (event.key === "c" && !typing && !event.metaKey && !event.ctrlKey) {
        event.preventDefault();
        setDialogOpen(true);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const visible = applyFilter(data.tickets, inboxFilter(tab, unassigned));
  const newButton = (
    <Button size="sm" onClick={() => setDialogOpen(true)}>
      <Plus />
      New ticket
    </Button>
  );

  return (
    <>
      <PageHeader title="Inbox" count={data.navCounts["/"]}>
        <Button size="sm" onClick={() => setDialogOpen(true)} title="New ticket (c)">
          <Plus />
          <span className="max-sm:sr-only">New ticket</span>
          <Kbd className="ml-0.5 hidden bg-primary-foreground/15 text-primary-foreground/80 md:inline-flex">
            C
          </Kbd>
        </Button>
      </PageHeader>

      <FilterTabs
        label="Ticket status"
        value={tab}
        onChange={setTab}
        tabs={INBOX_TABS.map((t) => ({
          id: t.id,
          label: t.label,
          count: inboxCount(data.tickets, t.id, unassigned),
        }))}
        trailing={
          <Toggle
            size="sm"
            variant="outline"
            pressed={unassigned}
            onPressedChange={setUnassigned}
            aria-label="Unassigned only"
            title="Show only tickets with no agent"
          >
            <UserX />
            <span className="max-sm:sr-only">Unassigned</span>
          </Toggle>
        }
      />

      <TicketTable
        tickets={visible}
        loading={data.loading}
        showStatus={tab === "all"}
        customerName={data.customerName}
        assigneeName={data.agentName}
        onSelect={(id) => router.push(`/tickets/${id}`)}
        empty={
          <EmptyState
            icon={<Inbox />}
            title={
              data.tickets.length === 0
                ? "No tickets"
                : unassigned
                  ? "Each ticket here has an agent"
                  : "No tickets with this status"
            }
            description={
              data.tickets.length === 0
                ? "A ticket shows here when a customer writes in. You can also open one after a phone call."
                : unassigned
                  ? "Turn off the Unassigned filter to see the tickets your team works on."
                  : "Select a different tab to see the other tickets."
            }
            action={data.tickets.length === 0 ? newButton : undefined}
          />
        }
      />

      <NewTicketDialog
        open={dialogOpen}
        customers={data.customers}
        onOpenChange={setDialogOpen}
        onCreate={async (draft) => {
          try {
            const result = await callFn<{ id: string }>("createTicket", {
              subject: draft.subject,
              body: draft.body,
              priority: draft.priority,
              ...(draft.customerId ? { customerId: draft.customerId } : {}),
            });
            toast("Ticket created", { description: draft.subject });
            if (result?.id) router.push(`/tickets/${result.id}`);
          } catch (err) {
            toast("The ticket was not created", {
              description: err instanceof Error ? err.message : undefined,
            });
            throw err;
          }
        }}
      />
    </>
  );
}
