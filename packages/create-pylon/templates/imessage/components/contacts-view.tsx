"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { Ban, Check, MessageCircle, MoreHorizontal, Plus, Undo2, UserRound } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { AddContactDialog } from "@/components/add-contact-dialog";
import { EmptyState } from "@/components/empty-state";
import { FilterTabs } from "@/components/filter-tabs";
import { PageHeader } from "@/components/page-header";
import { PersonAvatar } from "@/components/person-avatar";
import { ago } from "@/lib/format";
import { formatHandle } from "@/lib/handles";

export interface ContactRowView {
  id: string;
  name: string | null;
  handle: string;
  status: "allowed" | "blocked" | "unknown";
  optedOut: boolean;
  lastMessageAt: string | null;
  demo: boolean;
  /** The contact's conversation, when they have texted. */
  conversationHref: string | null;
}

type Filter = ContactRowView["status"];

const FILTERS: { value: Filter; label: string }[] = [
  { value: "allowed", label: "Allowed" },
  { value: "unknown", label: "Requests" },
  { value: "blocked", label: "Blocked" },
];

const EMPTY: Record<Filter, { title: string; description: string }> = {
  allowed: { title: "Nobody is on the allowlist", description: "Add a phone number or email to let the assistant answer it." },
  unknown: { title: "No requests", description: "Texts from numbers you have not allowed show here." },
  blocked: { title: "Nobody is blocked", description: "Texts from a blocked number are stored and never answered." },
};

/**
 * Who the assistant answers. Requests holds numbers that texted but are not
 * on the list; the owner allows or blocks them.
 */
export function ContactsView({
  contacts,
  onAdd,
  onStatus,
}: {
  contacts: ContactRowView[];
  onAdd: (handle: string, name: string) => Promise<void>;
  onStatus: (id: string, status: Filter) => void;
}) {
  const [filter, setFilter] = useState<Filter>("allowed");
  const [adding, setAdding] = useState(false);
  const shown = contacts.filter((c) => c.status === filter);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <PageHeader title="Allowlist" description="The assistant answers only the people on this list.">
        <Button onClick={() => setAdding(true)}>
          <Plus />
          <span className="max-sm:sr-only">Add contact</span>
        </Button>
      </PageHeader>
      <FilterTabs
        label="Allowlist status"
        value={filter}
        onChange={(id) => setFilter(id as Filter)}
        tabs={FILTERS.map((f) => ({
          id: f.value,
          label: f.label,
          count: contacts.filter((c) => c.status === f.value).length,
        }))}
      />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-[760px] px-3 py-4 md:px-6 md:py-6">
          {shown.length === 0 ? (
            <EmptyState
              icon={<UserRound />}
              title={EMPTY[filter].title}
              description={EMPTY[filter].description}
              action={
                filter === "allowed" ? (
                  <Button onClick={() => setAdding(true)}>
                    <Plus />
                    Add contact
                  </Button>
                ) : undefined
              }
            />
          ) : (
            <ul className="flex flex-col divide-y rounded-xl bg-background ring-1 ring-border">
              {shown.map((c) => (
                <li key={c.id}>
                  <ContactRow contact={c} onStatus={(s) => onStatus(c.id, s)} />
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>
      <AddContactDialog
        open={adding}
        onOpenChange={setAdding}
        onAdd={async (handle, name) => {
          await onAdd(handle, name);
          setFilter("allowed");
        }}
      />
    </div>
  );
}

function ContactRow({ contact: c, onStatus }: { contact: ContactRowView; onStatus: (status: Filter) => void }) {
  const title = c.name ?? formatHandle(c.handle);
  const details = [
    c.name ? formatHandle(c.handle) : "No name",
    `last text ${ago(c.lastMessageAt)}`,
    c.optedOut ? "texted STOP" : null,
    c.demo ? "sample" : null,
  ].filter(Boolean);

  return (
    <Item className="rounded-none border-0 px-4 py-3">
      <ItemMedia>
        <PersonAvatar name={c.name} handle={c.handle} size="sm" className="size-9" />
      </ItemMedia>
      <ItemContent className="min-w-0">
        <ItemTitle className="w-full text-[14px]">
          {c.conversationHref ? (
            <Link href={c.conversationHref} className="truncate hover:underline">
              {title}
            </Link>
          ) : (
            <span className="truncate">{title}</span>
          )}
        </ItemTitle>
        <ItemDescription className="truncate text-[12px]">{details.join(" · ")}</ItemDescription>
      </ItemContent>
      <ItemActions>
        {c.status !== "allowed" ? (
          <Button size="sm" onClick={() => onStatus("allowed")} className="max-sm:hidden">
            Allow
          </Button>
        ) : null}
        <DropdownMenu>
          <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${title}`} />}>
            <MoreHorizontal />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="min-w-44">
            {c.conversationHref ? (
              <>
                <DropdownMenuItem render={<Link href={c.conversationHref} />}>
                  <MessageCircle />
                  Open conversation
                </DropdownMenuItem>
                <DropdownMenuSeparator />
              </>
            ) : null}
            {c.status !== "allowed" ? (
              <DropdownMenuItem onSelect={() => onStatus("allowed")}>
                <Check />
                Allow
              </DropdownMenuItem>
            ) : null}
            {c.status === "blocked" ? (
              <DropdownMenuItem onSelect={() => onStatus("unknown")}>
                <Undo2 />
                Unblock
              </DropdownMenuItem>
            ) : (
              <DropdownMenuItem variant="destructive" onSelect={() => onStatus("blocked")}>
                <Ban />
                Block
              </DropdownMenuItem>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
      </ItemActions>
    </Item>
  );
}
