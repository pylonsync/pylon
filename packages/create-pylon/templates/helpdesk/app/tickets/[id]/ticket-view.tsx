"use client";

import { Link, callFn } from "@pylonsync/react";
import { ChevronRight, PanelRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from "@/components/ui/sheet";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { Thread } from "@/components/thread";
import { PriorityBadge, StatusBadge } from "@/components/priority-badge";
import { SlaIndicator } from "@/components/sla-indicator";
import { TicketDetails, type TicketPatch } from "@/components/ticket-details";
import { relativeTime } from "@/lib/format";
import { isOpen, ticketNumber } from "@/lib/tickets";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type WorkspaceData } from "../../workspace";

export function TicketView({ ticketId }: { ticketId: string }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <TicketPage data={data} ticketId={ticketId} />}</Workspace>
    </RequireAuth>
  );
}

function TicketPage({ data, ticketId }: { data: WorkspaceData; ticketId: string }) {
  const ticket = data.tickets.find((t) => t.id === ticketId);

  if (!ticket) {
    return (
      <>
        <PageHeader title="Ticket" />
        <EmptyState
          title={data.loading ? "Loading the ticket…" : "Ticket not found"}
          description={data.loading ? undefined : "Someone deleted it, or the link is wrong."}
          action={
            data.loading ? undefined : (
              <Button size="sm" variant="secondary" render={<Link href="/" />}>
                Back to the inbox
              </Button>
            )
          }
        />
      </>
    );
  }

  const customer = data.customers.find((c) => c.id === ticket.customerId) ?? null;
  const messages = data.messages.filter((m) => m.ticketId === ticket.id);
  const openForCustomer = customer
    ? data.tickets.filter((t) => t.customerId === customer.id && isOpen(t)).length
    : 0;

  async function change(patch: TicketPatch) {
    try {
      await callFn("setTicketState", { ticketId: ticket!.id, ...patch });
    } catch (err) {
      toast("The change did not save", {
        description: err instanceof Error ? err.message : undefined,
      });
    }
  }

  const details = (idPrefix: string) => (
    <TicketDetails
      ticket={ticket}
      agents={data.agents}
      userId={data.userId}
      customer={customer}
      openForCustomer={openForCustomer}
      idPrefix={idPrefix}
      onChange={(patch) => void change(patch)}
    />
  );

  return (
    <>
      <PageHeader
        title={ticket.subject}
        leading={
          <Link
            href="/"
            className="hidden items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
          >
            Inbox
            <ChevronRight className="size-3.5" />
          </Link>
        }
      >
        <SlaIndicator ticket={ticket} />
        <Sheet>
          <SheetTrigger render={<Button size="sm" variant="outline" className="lg:hidden" />}>
            <PanelRight />
            <span className="max-sm:sr-only">Details</span>
          </SheetTrigger>
          <SheetContent side="right" className="w-full overflow-y-auto sm:max-w-sm">
            <SheetHeader>
              <SheetTitle>Details</SheetTitle>
              <SheetDescription>{ticketNumber(ticket.id, ticket.createdAt)}</SheetDescription>
            </SheetHeader>
            <div className="px-4 pb-6">{details("sheet")}</div>
          </SheetContent>
        </Sheet>
      </PageHeader>

      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="border-b px-4 py-3 md:px-6 md:py-4">
            <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <span className="tabular">{ticketNumber(ticket.id, ticket.createdAt)}</span>
              <StatusBadge status={ticket.status} />
              <PriorityBadge priority={ticket.priority} />
              <span aria-hidden="true">·</span>
              <span className="truncate">Opened {relativeTime(ticket.createdAt)}</span>
            </div>
            <h2 className="mt-1.5 text-lg font-semibold leading-snug tracking-tight md:text-xl">
              {ticket.subject}
            </h2>
          </div>

          <Thread
            messages={messages}
            authorName={data.agentName}
            customerName={customer?.name ?? null}
            onSend={async (body, internal) => {
              try {
                await callFn("replyToTicket", { ticketId: ticket.id, body, internal });
                toast(internal ? "Note added" : "Reply sent");
              } catch (err) {
                toast(internal ? "The note did not save" : "The reply did not send", {
                  description: err instanceof Error ? err.message : undefined,
                });
                throw err;
              }
            }}
          />
        </div>

        <aside className="hidden w-72 shrink-0 overflow-y-auto border-l bg-surface-1 p-5 lg:block">
          {details("aside")}
        </aside>
      </div>
    </>
  );
}
