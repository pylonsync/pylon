"use client";

import { useState } from "react";
import { db, useRouter } from "@pylonsync/react";
import { Plus, Users } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { RecordDialog, type FieldSpec } from "@/components/record-dialog";
import { ClientActions } from "@/components/client-actions";
import { ClientsTable, type ClientSummary } from "@/components/clients-table";
import { ProjectDialog, type ProjectDraft } from "@/components/project-dialog";
import { RequireAuth } from "@/components/require-auth";
import { billableCents, minutesForProject } from "@/lib/work";
import { Workspace, type ClientRow, type WorkspaceData } from "../workspace";

const CLIENT_FIELDS: FieldSpec[] = [
  { name: "name", label: "Name", required: true, placeholder: "Northwind Logistics" },
  { name: "email", label: "Email", type: "email", placeholder: "dana@northwind.co" },
];

export function ClientsView() {
  return (
    <RequireAuth>
      <Workspace pathname="/clients">{(data) => <Clients data={data} />}</Workspace>
    </RequireAuth>
  );
}

function Clients({ data }: { data: WorkspaceData }) {
  const router = useRouter();
  // `undefined` is closed, `null` is a new client, a client is an edit.
  const [editing, setEditing] = useState<ClientRow | null | undefined>(undefined);
  // The client a new project is for, or null when that dialog is closed.
  const [projectFor, setProjectFor] = useState<string | null>(null);

  const rows: ClientSummary[] = [...data.clients]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((client) => {
      const projects = data.projects.filter((p) => p.clientId === client.id);
      let loggedMinutes = 0;
      let billable = 0;
      for (const project of projects) {
        const minutes = minutesForProject(project.id, data.entries);
        loggedMinutes += minutes;
        billable += billableCents(minutes, project.hourlyRateCents);
      }
      return { ...client, projectCount: projects.length, loggedMinutes, billableCents: billable };
    });

  function saveClient(values: Record<string, string>) {
    const record = { name: values.name, email: values.email ?? null };
    if (editing) {
      const id = editing.id;
      return reportFailure("The client was not saved", async () => {
        await db.update("Client", id, record);
        toast("Client saved", { description: record.name });
      });
    }
    return reportFailure("The client was not created", async () => {
      await db.insert("Client", record);
      toast("Client created", { description: record.name });
    });
  }

  // A new project: the form submits every field.
  async function createProject(draft: Partial<ProjectDraft>) {
    const id = await db.insert("Project", { ...draft, status: "active" });
    toast("Project created", { description: draft.name });
    if (typeof id === "string") router.push(`/projects/${id}`);
  }

  return (
    <>
      <PageHeader title="Clients" count={data.navCounts["/clients"]}>
        <Button size="sm" onClick={() => setEditing(null)}>
          <Plus />
          <span className="max-sm:sr-only">New client</span>
        </Button>
      </PageHeader>

      <ClientsTable
        clients={rows}
        loading={data.loading}
        actions={(client) => (
          <ClientActions
            name={client.name}
            onEdit={() => setEditing(data.clients.find((c) => c.id === client.id) ?? null)}
            onNewProject={() => setProjectFor(client.id)}
          />
        )}
        empty={
          <EmptyState
            icon={<Users />}
            title="No clients"
            description="A client is who the work is for. Projects belong to a client, and the billable totals show here."
            action={
              <Button size="sm" onClick={() => setEditing(null)}>
                <Plus />
                New client
              </Button>
            }
          />
        }
      />

      <RecordDialog
        open={editing !== undefined}
        title={editing ? "Edit client" : "New client"}
        submitLabel={editing ? "Save changes" : "Create client"}
        fields={CLIENT_FIELDS}
        initial={editing ? { name: editing.name, email: editing.email ?? "" } : undefined}
        onOpenChange={(open) => {
          if (!open) setEditing(undefined);
        }}
        onCreate={saveClient}
      />

      <ProjectDialog
        open={projectFor !== null}
        clients={data.clients}
        defaultClientId={projectFor ?? undefined}
        onOpenChange={(open) => {
          if (!open) setProjectFor(null);
        }}
        onSave={createProject}
      />
    </>
  );
}
