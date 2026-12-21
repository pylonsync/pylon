"use client";

import { Search } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";

/** The value of the "All" category tab. Categories are capitalized words. */
export const ALL_CATEGORIES = "all";

export type SortKey = "votes" | "newest";

export const SORTS: Array<{ id: SortKey; label: string }> = [
  { id: "votes", label: "Top voted" },
  { id: "newest", label: "Newest" },
];

/** The search box above the list. */
export function SearchBox({
  value,
  placeholder,
  onChange,
}: {
  value: string;
  placeholder: string;
  onChange: (value: string) => void;
}) {
  return (
    <InputGroup className="h-10 bg-background">
      <InputGroupAddon>
        <Search />
      </InputGroupAddon>
      <InputGroupInput
        type="search"
        value={value}
        placeholder={placeholder}
        aria-label="Search the directory"
        className="font-mono text-sm"
        onChange={(event) => onChange(event.target.value)}
      />
    </InputGroup>
  );
}

/**
 * The category filter: "All" and one tab for each category, each with its live
 * count. The row scrolls sideways on a phone.
 */
export function CategoryTabs({
  categories,
  counts,
  total,
  value,
  onChange,
}: {
  categories: string[];
  counts: Record<string, number>;
  total: number;
  value: string;
  onChange: (value: string) => void;
}) {
  const tabs = [{ id: ALL_CATEGORIES, label: "All", count: total }].concat(
    categories.map((category) => ({ id: category, label: category, count: counts[category] ?? 0 })),
  );
  return (
    <Tabs
      value={value}
      onValueChange={(next) => {
        if (typeof next === "string") onChange(next);
      }}
      className="min-w-0 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
    >
      <TabsList variant="line" aria-label="Category">
        {tabs.map((tab) => (
          <TabsTrigger key={tab.id} value={tab.id}>
            {tab.label}
            <span className="font-mono text-xs tabular-nums text-muted-foreground">{tab.count}</span>
          </TabsTrigger>
        ))}
      </TabsList>
    </Tabs>
  );
}

/** Top voted or newest first. One option is always on. */
export function SortToggle({
  value,
  onChange,
}: {
  value: SortKey;
  onChange: (value: SortKey) => void;
}) {
  return (
    <ToggleGroup
      size="sm"
      value={[value]}
      deselectable={false}
      aria-label="Sort"
      onValueChange={(next: string[]) => {
        const picked = next[0];
        if (picked === "votes" || picked === "newest") onChange(picked);
      }}
    >
      {SORTS.map((sort) => (
        <ToggleGroupItem key={sort.id} value={sort.id}>
          {sort.label}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
