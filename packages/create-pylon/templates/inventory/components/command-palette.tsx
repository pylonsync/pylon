"use client";

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { ArrowRight, FileText } from "lucide-react";
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { searchItems, type SearchItem } from "@/lib/search";

export interface CommandAction {
  id: string;
  label: string;
  run: () => void;
}

/**
 * ⌘K. Searches the synced replica in memory, so results show as you type
 * with no request per keystroke. `lib/search.ts` ranks the results, so the
 * command list does no filtering of its own.
 *
 * Items and actions come in as props, and the choice goes out through
 * `onSelect`.
 */
export function CommandPalette({
  open,
  items,
  actions = [],
  placeholder = "Search…",
  icons = {},
  onClose,
  onSelect,
}: {
  open: boolean;
  items: SearchItem[];
  actions?: CommandAction[];
  /** Input placeholder naming what can be found, such as "Search products…". */
  placeholder?: string;
  /** Icon per `SearchItem.type`. Unknown types get a document icon. */
  icons?: Record<string, ReactNode>;
  onClose: () => void;
  onSelect: (item: SearchItem) => void;
}) {
  const [query, setQuery] = useState("");
  // Each open starts with an empty query.
  useEffect(() => {
    if (open) setQuery("");
  }, [open]);

  const results = useMemo(() => searchItems(items, query), [items, query]);
  const shownActions = query.trim() ? [] : actions;

  return (
    <CommandDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      title="Command menu"
      description="Search records or run an action."
    >
      <Command filter={false} autoHighlight query={query} onQueryChange={setQuery}>
        <CommandInput placeholder={placeholder} aria-label={placeholder.replace(/…$/, "")} />
        <CommandList>
          <CommandEmpty>No matches for “{query}”</CommandEmpty>
          {shownActions.length > 0 ? (
            <CommandGroup heading="Actions">
              {shownActions.map((action) => (
                <CommandItem
                  key={action.id}
                  value={`action:${action.id}`}
                  label={action.label}
                  onSelect={() => {
                    action.run();
                    onClose();
                  }}
                >
                  <ArrowRight />
                  {action.label}
                </CommandItem>
              ))}
            </CommandGroup>
          ) : null}
          {results.length > 0 ? (
            <CommandGroup heading="Results">
              {results.map((item) => (
                <CommandItem
                  key={item.id}
                  value={item.id}
                  label={item.title}
                  onSelect={() => {
                    onSelect(item);
                    onClose();
                  }}
                >
                  {icons[item.type] ?? <FileText />}
                  <span className="flex-1 truncate">{item.title}</span>
                  {item.subtitle ? (
                    <span className="truncate text-xs text-muted-foreground">
                      {item.subtitle}
                    </span>
                  ) : null}
                </CommandItem>
              ))}
            </CommandGroup>
          ) : null}
        </CommandList>
      </Command>
    </CommandDialog>
  );
}
