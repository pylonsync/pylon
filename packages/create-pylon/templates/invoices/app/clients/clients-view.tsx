"use client";

import { useState } from "react";
import { db } from "@pylonsync/react";
import { Plus, Users } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { DataTable, type ColumnDef } from "@/components/data-table";
import { EmptyState } from "@/components/empty-state";
import { RecordDialog } from "@/components/record-dialog";
import { PersonAvatar } from "@/components/person-avatar";
import { money, totals } from "@/lib/billing";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type ClientRow } from "../workspace";

export function ClientsView() {
  const [open, setOpen] = useState(false);

  return (
    <RequireAuth>
      <Workspace pathname="/clients">
      {(data) => {
        // Outstanding per client, derived rather than stored — one less thing
        // to keep in sync when a payment lands.
        const outstanding = (clientId: string) =>
          data.invoices
            .filter((invoice) => invoice.clientId === clientId && invoice.status === "sent")
            .reduce(
              (sum, invoice) =>
                sum + totals(invoice, data.items, data.payments).balanceCents,
              0,
            );

        const columns: ColumnDef<ClientRow>[] = [
          {
            key: "name",
            header: "Client",
            className: "w-[60%] md:w-[34%]",
            cell: (row) => (
              <span className="flex min-w-0 items-center gap-2.5">
                <PersonAvatar name={row.name} shape="square" />
                <span className="min-w-0">
                  <span className="block truncate font-medium">{row.name}</span>
                  <span className="block truncate text-[12px] text-muted-foreground md:hidden">
                    {row.email ?? ""}
                  </span>
                </span>
              </span>
            ),
          },
          {
            key: "email",
            header: "Email",
            hideBelow: "md",
            cell: (row) =>
              row.email ? (
                <a
                  href={`mailto:${row.email}`}
                  onClick={(event) => event.stopPropagation()}
                  className="text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
                >
                  {row.email}
                </a>
              ) : (
                <span className="text-muted-foreground">—</span>
              ),
          },
          {
            key: "invoices",
            header: "Invoices",
            numeric: true,
            hideBelow: "sm",
            className: "w-[100px]",
            cell: (row) =>
              data.invoices.filter((invoice) => invoice.clientId === row.id).length,
          },
          {
            key: "outstanding",
            header: "Outstanding",
            numeric: true,
            className: "w-[120px] md:w-[140px]",
            cell: (row) => {
              const value = outstanding(row.id);
              return (
                <span className={value > 0 ? "" : "text-muted-foreground"}>
                  {money(value)}
                </span>
              );
            },
          },
        ];

        const rows = [...data.clients].sort((a, b) => a.name.localeCompare(b.name));

        return (
          <>
            <PageHeader title="Clients" count={data.navCounts["/clients"]}>
              <Button size="sm" onClick={() => setOpen(true)}>
                <Plus />
                <span className="max-sm:sr-only">New client</span>
              </Button>
            </PageHeader>

            <DataTable
              rows={rows}
              columns={columns}
              loading={data.loading}
              label="Clients"
              empty={
                <EmptyState
                  icon={<Users />}
                  title="No clients"
                  description="A client is who you bill. The address you add here shows on each invoice."
                  action={
                    <Button size="sm" onClick={() => setOpen(true)}>
                      <Plus />
                      New client
                    </Button>
                  }
                />
              }
            />

            <RecordDialog
              open={open}
              title="New client"
              submitLabel="Add client"
              onOpenChange={setOpen}
              fields={[
                { name: "name", label: "Name", required: true, placeholder: "Northwind Logistics" },
                { name: "email", label: "Billing email", type: "email", placeholder: "ap@northwind.co" },
                { name: "address", label: "Address", placeholder: "412 Dock Road, Rotterdam" },
                { name: "taxId", label: "Tax ID", placeholder: "VAT / company number" },
              ]}
              onCreate={async (values) => {
                try {
                  await db.insert("Client", values);
                  toast("Client added", { description: values.name });
                } catch (err) {
                  toast("The client was not added", {
                    description: err instanceof Error ? err.message : undefined,
                  });
                  throw err;
                }
              }}
            />
          </>
        );
      }}
      </Workspace>
    </RequireAuth>
  );
}
