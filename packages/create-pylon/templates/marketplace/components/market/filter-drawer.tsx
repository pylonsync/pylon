"use client";

import { SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerHeader,
  DrawerTitle,
  DrawerTrigger,
} from "@/components/ui/drawer";
import type { CategoryFilter } from "@/lib/catalog";
import { FilterRow, type SortFilter } from "./browse-filters";

/** The category and sort filters in a bottom drawer, for phones. */
export function FilterDrawer({ categories, sorts }: { categories: CategoryFilter[]; sorts: SortFilter[] }) {
  const category = categories.find((c) => c.current);
  const sort = sorts.find((s) => s.current);
  const active = (category && category.id !== "all" ? 1 : 0) + (sort && sort.id !== "latest" ? 1 : 0);
  return (
    <Drawer>
      <DrawerTrigger render={<Button variant="outline" className="h-10 rounded-full px-4" />}>
        <SlidersHorizontal aria-hidden="true" />
        Filters
        {active > 0 ? <span className="tabular-nums text-muted-foreground">{active}</span> : null}
      </DrawerTrigger>
      <DrawerContent className="max-h-[85dvh]">
        <DrawerHeader>
          <DrawerTitle>Filters</DrawerTitle>
          <DrawerDescription>
            {category?.label ?? "All"} · {sort?.label ?? "Newest"}
          </DrawerDescription>
        </DrawerHeader>
        <div className="flex flex-col gap-5 overflow-y-auto px-2 pb-6">
          <section aria-labelledby="drawer-sort" className="flex flex-col">
            <h3 id="drawer-sort" className="px-3 pb-1 text-sm font-medium text-muted-foreground">
              Sort
            </h3>
            {sorts.map((s) => (
              <FilterRow key={s.id} href={s.href} label={s.label} current={s.current} />
            ))}
          </section>
          <section aria-labelledby="drawer-category" className="flex flex-col">
            <h3 id="drawer-category" className="px-3 pb-1 text-sm font-medium text-muted-foreground">
              Category
            </h3>
            {categories.map((c) => (
              <FilterRow key={c.id} href={c.href} label={c.label} count={c.count} current={c.current} />
            ))}
          </section>
        </div>
      </DrawerContent>
    </Drawer>
  );
}
