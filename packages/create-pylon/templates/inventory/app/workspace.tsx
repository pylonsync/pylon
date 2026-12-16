"use client";

import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { callFn, db, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { Package } from "lucide-react";
import { toast } from "@/components/ui/toast";
import { AppShell } from "@/components/app-shell";
import { CommandPalette } from "@/components/command-palette";
import { MovementDialog, type MovementDraft } from "@/components/movement-dialog";
import type { SearchItem } from "@/lib/search";
import {
  onHandByProduct,
  reasonById,
  signedQuantity,
  summarize,
  type Movement,
  type Product,
  type Summary,
} from "@/lib/stock";

export type ProductRow = Product;
export type MovementRow = Movement;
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
  products: ProductRow[];
  movements: MovementRow[];
  /** Everyone with an account, and the emails invited to make one. */
  users: UserRow[];
  invites: InviteRow[];
  /** The signed-in member's id. */
  userId: string | null;
  /** On-hand for every product, computed once per render rather than per row. */
  levels: Map<string, number>;
  productName: (id: string | null | undefined) => string | null;
  actorName: (id: string | null | undefined) => string | null;
  /** Totals from the ledger: SKUs, units, value, low and out counts. */
  summary: Summary;
  /**
   * The number beside each nav link, keyed by href. Page headers and tabs
   * read the same summary, so the sidebar and the page can't disagree.
   */
  navCounts: Record<string, number>;
  /** Opens the movement dialog, with a product chosen when one is given. */
  recordMovement: (productId?: string) => void;
  loading: boolean;
}

/** True while the person types in a field, where a letter is text, not a shortcut. */
function isTyping(target: EventTarget | null): boolean {
  const element = target as HTMLElement | null;
  return (
    !!element &&
    (element.tagName === "INPUT" || element.tagName === "TEXTAREA" || element.isContentEditable)
  );
}

/**
 * The app shell, and the ONLY place that touches `db`.
 *
 * Every view below receives plain data through the render prop and reports
 * changes through callbacks, which is what lets the components in `components/`
 * render from fixtures in a test with nothing mocked.
 *
 * The queries are live: a movement recorded at the back door updates the level
 * on the shop floor's screen immediately, so nobody sells what was just
 * damaged.
 */
export function Workspace({
  pathname,
  children,
}: {
  pathname: string;
  children: (data: WorkspaceData) => ReactNode;
}) {
  const router = useRouter();
  // The signed-in identity comes from the CLIENT session, not from an SSR
  // prop: the session cookie is SameSite=Lax and browsers withhold it inside
  // the builder's cross-site preview iframe, so a server-resolved email would
  // be empty exactly where this app is most often viewed.
  const { signOut, userId } = useAuth();
  const { data: products, loading } = db.useQuery<ProductRow>("Product");
  const { data: movements } = db.useQuery<MovementRow>("Movement");
  const { data: users } = db.useQuery<UserRow>("User");
  const { data: invites } = db.useQuery<InviteRow>("Invite");

  // Whoever is signed in, named from the synced User row rather than an
  // SSR prop. See the note on useAuth above.
  const me = (users ?? []).find((user) => user.id === userId);

  const [paletteOpen, setPaletteOpen] = useState(false);
  // The movement dialog lives here so every page, the ⌘K menu and the "m"
  // shortcut open the same one. `undefined` is closed; "" has no product yet.
  const [movementFor, setMovementFor] = useState<string | undefined>(undefined);
  const seeded = useRef(false);

  const productList = products ?? [];
  const movementProductArchived = Boolean(
    movementFor && productList.find((product) => product.id === movementFor)?.archived,
  );
  useEffect(() => {
    if (movementProductArchived) setMovementFor(undefined);
  }, [movementProductArchived]);
  const movementList = movements ?? [];

  // A brand-new workspace gets a realistic shelf once, so the app never opens
  // empty. `seedWorkspace` no-ops when anything exists, and the ref stops a
  // re-render from firing a second call mid-flight.
  useEffect(() => {
    if (loading || seeded.current) return;
    if (productList.length > 0) {
      seeded.current = true;
      return;
    }
    seeded.current = true;
    callFn("seedWorkspace", {}).catch(() => {
      seeded.current = false;
    });
  }, [loading, productList.length]);

  // ⌘K / Ctrl+K anywhere. "/" opens search and "m" records a movement when
  // the person is not typing and no dialog or menu is open.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
        return;
      }
      if (isTyping(event.target) || event.metaKey || event.ctrlKey || event.altKey) return;
      if (document.querySelector("[role=dialog], [role=alertdialog], [role=menu]")) return;
      if (event.key === "/") {
        event.preventDefault();
        setPaletteOpen(true);
      } else if (event.key === "m") {
        event.preventDefault();
        setMovementFor("");
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // One pass over the ledger for the whole render. Calling onHand() per row
  // would be O(products x movements).
  const levels = useMemo(() => onHandByProduct(movementList), [movementList]);
  const productById = useMemo(
    () => new Map(productList.map((p) => [p.id, p] as const)),
    [productList],
  );
  const userById = useMemo(
    () => new Map((users ?? []).map((u) => [u.id, u] as const)),
    [users],
  );

  const searchIndex = useMemo<SearchItem[]>(
    () =>
      productList.map((product) => ({
        id: `product:${product.id}`,
        type: "product",
        title: product.name,
        subtitle: product.sku,
        href: `/products/${product.id}`,
        keywords: product.category ?? undefined,
      })),
    [productList],
  );

  const summary = summarize(productList, movementList);
  const navCounts = {
    "/": summary.skuCount,
    "/movements": movementList.length,
    "/team": (users ?? []).length,
  };

  const data: WorkspaceData = {
    products: productList,
    movements: movementList,
    users: users ?? [],
    invites: invites ?? [],
    userId: userId ?? null,
    levels,
    productName: (id) => productById.get(id ?? "")?.name ?? null,
    actorName: (id) => {
      const user = userById.get(id ?? "");
      return user?.displayName || user?.email || null;
    },
    summary,
    navCounts,
    recordMovement: (productId) => setMovementFor(productId ?? ""),
    loading,
  };

  async function record(draft: MovementDraft) {
    await callFn("recordMovement", {
      productId: draft.productId,
      delta: draft.delta,
      reason: draft.reason,
      ...(draft.note ? { note: draft.note } : {}),
    });
    const product = productById.get(draft.productId)?.name ?? "";
    const reason = reasonById(draft.reason)?.label ?? draft.reason;
    toast("Movement recorded", {
      description: `${product}: ${signedQuantity(draft.delta)} (${reason})`,
    });
  }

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

      <MovementDialog
        // Closes if its product is archived while it is open: an archived
        // product takes no movements.
        open={movementFor !== undefined && !movementProductArchived}
        products={productList.filter((product) => !product.archived)}
        currentLevel={(id) => levels.get(id) ?? 0}
        defaultProductId={movementFor || undefined}
        onOpenChange={(open) => {
          if (!open) setMovementFor(undefined);
        }}
        onRecord={record}
      />

      <CommandPalette
        open={paletteOpen}
        items={searchIndex}
        actions={[
          {
            id: "record-movement",
            label: "Record a movement",
            run: () => setMovementFor(""),
          },
          {
            id: "new-product",
            label: "New product",
            run: () => router.push("/?new=product"),
          },
          {
            id: "reorder",
            label: `Needs reorder (${summary.lowCount + summary.outCount})`,
            run: () => router.push("/?filter=reorder"),
          },
          {
            id: "go-movements",
            label: "Go to Movements",
            run: () => router.push("/movements"),
          },
          {
            id: "go-team",
            label: "Invite a teammate",
            run: () => router.push("/team"),
          },
        ]}
        placeholder="Search products by name, SKU, or category…"
        icons={{ product: <Package /> }}
        onClose={() => setPaletteOpen(false)}
        onSelect={(item) => router.push(item.href)}
      />
    </AppShell>
  );
}
