"use client";

import { useEffect, useState } from "react";
import { callFn } from "@pylonsync/react";
import { Plus, Users } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { saveThenRefresh } from "@/lib/save-then-refresh";
import { EmptyState } from "@/components/empty-state";
import { ClientDialog, type ClientDraft } from "@/components/studio/client-dialog";
import { ClientTable } from "@/components/studio/client-table";
import { ConfirmDialog } from "@/components/studio/confirm-dialog";
import { FilterTabs } from "@/components/studio/filter-tabs";
import { PageHeader } from "@/components/studio/page-header";
import { PanelSkeleton } from "@/components/studio/panel-skeleton";
import type { ClientRow, OwnerClientsResult } from "@/lib/agency";
import { CLIENT_STATUS, type ClientStatus } from "@/lib/studio";

type Filter = ClientStatus | "all";

/**
 * `/dashboard/clients`: the studio's contacts. They are private, so they
 * load through the owner-only `clientsForOwner` and never sync to a browser.
 */
export function ClientsPanel() {
  const [clients, setClients] = useState<ClientRow[] | null>(null);
  const [filter, setFilter] = useState<Filter>("all");
  const [editing, setEditing] = useState<ClientRow | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [deleting, setDeleting] = useState<ClientRow | null>(null);

  async function load() {
    const result = await callFn<OwnerClientsResult>("clientsForOwner", {});
    if (result.authorized) setClients(result.clients);
  }
  useEffect(() => {
    void reportFailure("The clients did not load", load).catch(() => {});
  }, []);

  function open(client: ClientRow | null) {
    setEditing(client);
    setDialogOpen(true);
  }

  async function save(draft: ClientDraft, changes: Partial<ClientDraft>) {
    // A new client sends every field. An edit sends only the changed fields.
    const fields = editing ? changes : draft;
    await saveThenRefresh(
      "The client did not save",
      () =>
        callFn("upsertClient", {
          id: editing?.id,
          name: fields.name?.trim(),
          company: fields.company?.trim(),
          email: fields.email?.trim(),
          phone: fields.phone?.trim(),
          status: fields.status,
          notes: fields.notes?.trim(),
        }),
      load,
    );
    toast(editing ? "Client saved" : "Client added");
  }

  async function remove(client: ClientRow) {
    await reportFailure(`${client.name} is not deleted`, async () => {
      const result = await callFn<{ ok: boolean; invoices: number }>("deleteClient", { id: client.id });
      if (!result.ok) {
        const invoices = `${result.invoices} ${result.invoices === 1 ? "invoice" : "invoices"}`;
        throw new Error(`The client has ${invoices}. Delete the ${invoices} first.`);
      }
    });
    toast(`${client.name} is deleted`);
    await reportFailure("The list did not refresh. Reload the page.", load).catch(() => {});
  }

  if (!clients) return <PanelSkeleton stats={false} />;

  const table = (rows: ClientRow[]) => (
    <ClientTable
      clients={rows}
      onEdit={open}
      onDelete={setDeleting}
      empty={
        <EmptyState
          className="border"
          icon={<Users />}
          title="No clients"
          description="Add a contact to keep their details and status."
          action={<Button onClick={() => open(null)}>New client</Button>}
        />
      }
    />
  );

  return (
    <>
      <PageHeader title="Clients" description="Contacts and their status. Only you can see clients.">
        <Button onClick={() => open(null)}>
          <Plus />
          New client
        </Button>
      </PageHeader>
      <div className="p-4 md:p-8">
        <FilterTabs<Filter>
          label="Clients"
          value={filter}
          onValueChange={setFilter}
          tabs={[
            { value: "all" as const, label: "All", count: clients.length, content: table(clients) },
            ...(Object.keys(CLIENT_STATUS) as ClientStatus[]).map((status) => {
              const rows = clients.filter((c) => c.status === status);
              return { value: status, label: CLIENT_STATUS[status].label, count: rows.length, content: table(rows) };
            }),
          ]}
        />
      </div>
      <ClientDialog open={dialogOpen} client={editing} onOpenChange={setDialogOpen} onSave={save} />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(next) => (next ? null : setDeleting(null))}
        title={`Delete ${deleting?.name ?? "this client"}?`}
        description="The contact and the notes go away. You cannot undo this."
        onConfirm={async () => {
          if (deleting) await remove(deleting);
        }}
      />
    </>
  );
}
