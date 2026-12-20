"use client";

import React, { useEffect, useMemo, useState } from "react";
import { callFn, db, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { Building2, CircleDollarSign, User } from "lucide-react";
import { AppShell } from "@/components/app-shell";
import { CommandPalette } from "@/components/command-palette";
import type { SearchItem } from "@/lib/search";
import { isOpen } from "@/lib/pipeline";
import { useDemoSeed } from "@/lib/use-demo-seed";
import { SEED_COMPANIES, SEED_CONTACTS, SEED_DEALS } from "@/lib/seed";

export interface CompanyRow {
  id: string;
  name: string;
  domain?: string | null;
  industry?: string | null;
  size?: string | null;
  createdAt?: string | null;
}
export interface ContactRow {
  id: string;
  name: string;
  email?: string | null;
  phone?: string | null;
  title?: string | null;
  companyId?: string | null;
  createdAt?: string | null;
}
export interface DealRow {
  id: string;
  title: string;
  value?: number | null;
  stage: string;
  companyId?: string | null;
  contactId?: string | null;
  closeDate?: string | null;
  ownerId?: string | null;
  createdAt?: string | null;
  updatedAt?: string | null;
}
export interface ActivityRow {
  id: string;
  kind: string;
  body: string;
  dealId?: string | null;
  contactId?: string | null;
  ownerId?: string | null;
  createdAt?: string | null;
}
export interface UserRow {
  id: string;
  email: string;
  displayName?: string | null;
  createdAt?: string | null;
}
export interface InviteRow {
  id: string;
  email: string;
  invitedBy?: string | null;
  createdAt?: string | null;
}

export interface WorkspaceData {
  companies: CompanyRow[];
  contacts: ContactRow[];
  deals: DealRow[];
  activities: ActivityRow[];
  /** Everyone with an account, and the emails invited to make one. */
  users: UserRow[];
  invites: InviteRow[];
  /** The signed-in member's id. */
  userId: string | null;
  companyName: (id: string | null | undefined) => string | null;
  ownerName: (id: string | null | undefined) => string | null;
  /**
   * The number beside each nav link, keyed by href. Page headers read the same
   * map, so the sidebar and the page can't disagree.
   */
  navCounts: Record<string, number>;
  loading: boolean;
}

/**
 * The app shell, and the ONLY place that touches `db`.
 *
 * Every screen below receives plain data through the render prop and reports
 * changes through callbacks, which is what keeps the components in
 * `components/` renderable from fixtures in a test with nothing mocked.
 *
 * Each `db.useQuery` is live: when a teammate moves a deal, the row arrives
 * here and the board re-renders. Your own writes take exactly the same path,
 * so there's one behaviour to reason about rather than two.
 */
export function Workspace({
  pathname,
  children,
}: {
  pathname: string;
  children: (data: WorkspaceData) => React.ReactNode;
}) {
  const router = useRouter();
  // The signed-in identity comes from the CLIENT session, not from an SSR
  // prop: the session cookie is SameSite=Lax and browsers withhold it inside
  // the builder's cross-site preview iframe, so a server-resolved email would
  // be empty exactly where this app is most often viewed.
  const { signOut, userId } = useAuth();
  const { data: companies, loading: loadingCompanies } =
    db.useQuery<CompanyRow>("Company");
  const { data: contacts, loading: loadingContacts } = db.useQuery<ContactRow>("Contact");
  const { data: deals, loading: loadingDeals } = db.useQuery<DealRow>("Deal");
  const { data: activities } = db.useQuery<ActivityRow>("Activity");
  const { data: users } = db.useQuery<UserRow>("User");
  const { data: invites } = db.useQuery<InviteRow>("Invite");

  // Whoever is signed in, named from the synced User row rather than an
  // SSR prop — see the note on useAuth above.
  const me = (users ?? []).find((user) => user.id === userId);

  const [paletteOpen, setPaletteOpen] = useState(false);

  const companyList = companies ?? [];
  const contactList = contacts ?? [];
  const dealList = deals ?? [];

  // A brand-new workspace gets a realistic pipeline once, so the app never
  // opens on an empty board. `seedWorkspace` no-ops when anything exists.
  // Until its rows sync, the views show their loading state.
  const replicaLoading = loadingCompanies || loadingContacts || loadingDeals;
  const { seeding } = useDemoSeed({
    loading: replicaLoading,
    empty: companyList.length === 0 && contactList.length === 0 && dealList.length === 0,
    // The seed syncs in more than one batch. Waiting for every seeded row
    // keeps a half-synced board (empty stage columns) off the screen.
    arrived:
      companyList.length >= SEED_COMPANIES.length &&
      contactList.length >= SEED_CONTACTS.length &&
      dealList.length >= SEED_DEALS.length,
    seed: () => callFn<{ seeded: boolean }>("seedWorkspace", {}),
  });
  const loading = replicaLoading || seeding;

  // ⌘K / Ctrl+K anywhere, and "/" when you're not already typing.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
      } else if (event.key === "/" && !typing) {
        event.preventDefault();
        setPaletteOpen(true);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const byId = useMemo(() => {
    const companyById = new Map(companyList.map((c) => [c.id, c] as const));
    const userById = new Map((users ?? []).map((u) => [u.id, u] as const));
    return { companyById, userById };
  }, [companyList, users]);

  const searchIndex = useMemo<SearchItem[]>(
    () => [
      ...dealList.map((deal) => ({
        id: `deal:${deal.id}`,
        type: "deal" as const,
        title: deal.title,
        subtitle: byId.companyById.get(deal.companyId ?? "")?.name,
        href: `/deals/${deal.id}`,
      })),
      ...companyList.map((company) => ({
        id: `company:${company.id}`,
        type: "company" as const,
        title: company.name,
        subtitle: company.domain ?? undefined,
        href: "/companies",
        keywords: company.industry ?? undefined,
      })),
      ...contactList.map((contact) => ({
        id: `contact:${contact.id}`,
        type: "contact" as const,
        title: contact.name,
        subtitle: byId.companyById.get(contact.companyId ?? "")?.name,
        href: "/contacts",
        keywords: `${contact.email ?? ""} ${contact.title ?? ""}`,
      })),
    ],
    [dealList, companyList, contactList, byId],
  );

  // No counts while loading: a 0 there reads as an empty workspace.
  const navCounts: Record<string, number> = loading
    ? {}
    : {
        "/": dealList.filter(isOpen).length,
        "/companies": companyList.length,
        "/contacts": contactList.length,
        "/team": (users ?? []).length,
      };

  const data: WorkspaceData = {
    companies: companyList,
    contacts: contactList,
    deals: dealList,
    activities: activities ?? [],
    users: users ?? [],
    invites: invites ?? [],
    userId: userId ?? null,
    companyName: (id) => byId.companyById.get(id ?? "")?.name ?? null,
    ownerName: (id) => {
      const user = byId.userById.get(id ?? "");
      return user?.displayName || user?.email || null;
    },
    navCounts,
    loading,
  };

  return (
    <AppShell
      sidebar={{
        user: { name: me?.displayName ?? "", email: me?.email ?? "" },
        pathname,
        counts: navCounts,
        onOpenCommand: () => setPaletteOpen(true),
        onSignOut: () => void signOut(),
      }}
    >
      {children(data)}

      <CommandPalette
        open={paletteOpen}
        items={searchIndex}
        actions={[
          {
            id: "new-deal",
            label: "New deal",
            run: () => router.push("/?new=deal"),
          },
          {
            id: "go-companies",
            label: "Go to Companies",
            run: () => router.push("/companies"),
          },
          {
            id: "go-contacts",
            label: "Go to Contacts",
            run: () => router.push("/contacts"),
          },
          {
            id: "go-team",
            label: "Invite a teammate",
            run: () => router.push("/team"),
          },
        ]}
        placeholder="Search deals, companies, contacts…"
        icons={{ deal: <CircleDollarSign />, company: <Building2 />, contact: <User /> }}
        onClose={() => setPaletteOpen(false)}
        onSelect={(item) => router.push(item.href)}
      />
    </AppShell>
  );
}
