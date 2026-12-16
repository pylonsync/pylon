"use client";

import { db } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { ItemComposer } from "@/components/item-composer";
import { ItemList, ItemListSkeleton, type ItemRow } from "@/components/item-list";

// `<EnsureGuest>` mints a guest session on first load (POST /api/auth/guest),
// so the list works with no sign-in. Each visitor is their own user, and the
// policy in app.ts keeps their items private.
export function Items() {
  return (
    <EnsureGuest fallback={<ItemListSkeleton />}>
      <LiveItems />
    </EnsureGuest>
  );
}

// The only component that touches `db`. `db.useQuery` is a live subscription:
// it re-renders when an item is added here or in another tab. `db.insert` is
// optimistic: the row shows at once and rolls back if the server refuses it.
function LiveItems() {
  const { data: items, loading } = db.useQuery<ItemRow>("Item");

  async function add(text: string) {
    try {
      // No userId is sent: `field.owner()` stamps it on the server.
      await db.insert("Item", { text });
    } catch (err) {
      toast.error("The item was not saved", { description: message(err) });
      throw err;
    }
  }

  async function remove(item: ItemRow) {
    try {
      await db.delete("Item", item.id);
      toast("Item deleted", { description: item.text });
    } catch (err) {
      toast.error("The item was not deleted", { description: message(err) });
      throw err;
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <ItemComposer onAdd={add} />
      <ItemList items={items ?? []} loading={loading} onDelete={remove} />
    </div>
  );
}

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
