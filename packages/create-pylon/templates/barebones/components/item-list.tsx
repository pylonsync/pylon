"use client";

import { ListTodo } from "lucide-react";
import { Item, ItemActions, ItemContent, ItemGroup, ItemTitle } from "@/components/ui/item";
import { Skeleton } from "@/components/ui/skeleton";
import { EmptyState } from "@/components/empty-state";
import { DeleteItem } from "@/components/delete-item";

export interface ItemRow {
  id: string;
  text: string;
}

/** The items, newest last, each with a delete action. */
export function ItemList({
  items,
  loading,
  onDelete,
}: {
  items: ItemRow[];
  loading: boolean;
  onDelete: (item: ItemRow) => Promise<void>;
}) {
  if (loading && items.length === 0) return <ItemListSkeleton />;

  if (items.length === 0) {
    return (
      <EmptyState
        icon={<ListTodo />}
        title="No items"
        description="Add an item above. Open a second tab to see it sync."
        className="border border-dashed"
      />
    );
  }

  return (
    <ItemGroup aria-label="Items" className="gap-2">
      {items.map((item) => (
        <Item key={item.id} variant="outline" size="sm">
          <ItemContent className="min-w-0">
            <ItemTitle className="line-clamp-none w-full truncate">{item.text}</ItemTitle>
          </ItemContent>
          <ItemActions>
            <DeleteItem text={item.text} onDelete={() => onDelete(item)} />
          </ItemActions>
        </Item>
      ))}
    </ItemGroup>
  );
}

/** Three rows in the shape of the list. */
export function ItemListSkeleton() {
  return (
    <div className="flex flex-col gap-2" aria-busy="true">
      {[0, 1, 2].map((row) => (
        <div key={row} className="flex h-12 items-center rounded-lg border px-3">
          <Skeleton className="h-4 w-2/3" />
        </div>
      ))}
    </div>
  );
}
