"use client";

import type { ReactNode } from "react";
import { Mail, MoreHorizontal, Pencil, Trash2 } from "lucide-react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { DataTable, type ColumnDef } from "@/components/data-table";
import type { ClientRow } from "@/lib/agency";
import { CLIENT_STATUS, statusInfo } from "@/lib/studio";
import { StatusBadge } from "./status-badge";

/** The studio's contacts. A click on a row opens it for editing. */
export function ClientTable({
  clients,
  empty,
  onEdit,
  onDelete,
}: {
  clients: ClientRow[];
  empty: ReactNode;
  onEdit: (client: ClientRow) => void;
  onDelete: (client: ClientRow) => void;
}) {
  const columns: ColumnDef<ClientRow>[] = [
    {
      key: "name",
      header: "Name",
      className: "w-auto",
      cell: (client) => (
        <span className="flex min-w-0 items-center gap-2.5">
          <Avatar size="sm" aria-hidden="true">
            <AvatarFallback className="text-xs">{(client.name.trim()[0] || "?").toUpperCase()}</AvatarFallback>
          </Avatar>
          <span className="flex min-w-0 flex-col">
            <span className="truncate font-medium">{client.name}</span>
            <span className="truncate text-xs text-muted-foreground">{client.company || "No company"}</span>
          </span>
        </span>
      ),
    },
    {
      key: "contact",
      header: "Contact",
      hideBelow: "md",
      className: "w-[34%]",
      cell: (client) => (
        <span className="flex min-w-0 flex-col text-muted-foreground">
          <span className="truncate">{client.email || "No email"}</span>
          {client.phone ? <span className="truncate text-xs">{client.phone}</span> : null}
        </span>
      ),
    },
    {
      key: "status",
      header: "Status",
      className: "w-28",
      cell: (client) => {
        const status = statusInfo(CLIENT_STATUS, client.status);
        return <StatusBadge label={status.label} tone={status.tone} />;
      },
    },
    {
      key: "actions",
      header: "",
      className: "w-16",
      cell: (client) => (
        <span>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${client.name}`} />}
            >
              <MoreHorizontal />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-48">
              <DropdownMenuItem onSelect={() => onEdit(client)}>
                <Pencil />
                Edit
              </DropdownMenuItem>
              {client.email ? (
                <DropdownMenuItem render={<a href={`mailto:${client.email}`} />}>
                  <Mail />
                  Send an email
                </DropdownMenuItem>
              ) : null}
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => onDelete(client)}>
                <Trash2 />
                Delete
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </span>
      ),
    },
  ];

  return (
    <div className="overflow-hidden rounded-xl border">
      <DataTable label="Clients" rows={clients} columns={columns} onRowClick={onEdit} empty={empty} />
    </div>
  );
}
