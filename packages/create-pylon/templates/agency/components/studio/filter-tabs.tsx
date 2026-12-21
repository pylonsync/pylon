"use client";

import type { ReactNode } from "react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";

export interface FilterTab<T extends string> {
  value: T;
  label: string;
  count: number;
  content: ReactNode;
}

/** A list split by status: one tab for each filter, each with its count. */
export function FilterTabs<T extends string>({
  label,
  tabs,
  value,
  onValueChange,
}: {
  /** The accessible name of the tab list. */
  label: string;
  tabs: FilterTab<T>[];
  value: T;
  onValueChange: (value: T) => void;
}) {
  return (
    <Tabs
      value={value}
      onValueChange={(next) => {
        const match = tabs.find((tab) => tab.value === next);
        if (match) onValueChange(match.value);
      }}
      className="gap-4"
    >
      <div className="-mx-4 overflow-x-auto px-4 md:mx-0 md:px-0">
        <TabsList variant="line" aria-label={label}>
          {tabs.map((tab) => (
            <TabsTrigger key={tab.value} value={tab.value} className="flex-none">
              {tab.label}
              <span className="text-xs text-muted-foreground tabular-nums">{tab.count}</span>
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {tabs.map((tab) => (
        <TabsContent key={tab.value} value={tab.value}>
          {tab.content}
        </TabsContent>
      ))}
    </Tabs>
  );
}
