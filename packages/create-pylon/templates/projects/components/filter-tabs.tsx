import type { ReactNode } from "react";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";

export interface FilterTab {
  id: string;
  label: string;
  count?: number;
}

/**
 * The filters of a list under the page header, each with its count. On a
 * phone the row scrolls sideways inside itself.
 */
export function FilterTabs({
  tabs,
  value,
  onChange,
  label,
  trailing,
  className,
}: {
  tabs: FilterTab[];
  value: string;
  onChange: (id: string) => void;
  /** The accessible name of the tab list, such as "Project status". */
  label: string;
  /** More controls at the end of the row, such as a toggle. */
  trailing?: ReactNode;
  className?: string;
}) {
  return (
    <div
      className={cn(
        "flex h-11 shrink-0 items-center gap-3 border-b px-3 md:px-5",
        className,
      )}
    >
      <Tabs
        value={value}
        onValueChange={(next) => {
          if (typeof next === "string") onChange(next);
        }}
        className="min-w-0 flex-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
      >
        <TabsList variant="line" aria-label={label}>
          {tabs.map((tab) => (
            <TabsTrigger key={tab.id} value={tab.id}>
              {tab.label}
              {typeof tab.count === "number" ? (
                <span className="tabular text-xs text-muted-foreground">{tab.count}</span>
              ) : null}
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>
      {trailing ? <div className="flex shrink-0 items-center gap-2">{trailing}</div> : null}
    </div>
  );
}
