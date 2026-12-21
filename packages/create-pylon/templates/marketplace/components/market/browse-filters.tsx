import { Check } from "lucide-react";
import { buttonVariants } from "@/components/ui/button";
import type { CategoryFilter } from "@/lib/catalog";
import { cn } from "@/lib/utils";

export interface SortFilter {
  id: string;
  label: string;
  href: string;
  current: boolean;
}

/** The sort links. On a phone they are in the filters drawer. */
export function SortLinks({ sorts }: { sorts: SortFilter[] }) {
  return (
    <nav aria-label="Sort listings" className="flex shrink-0 items-center gap-1 rounded-full border bg-muted p-1">
      {sorts.map((s) => (
        <a
          key={s.id}
          href={s.href}
          aria-current={s.current ? "true" : undefined}
          className={cn(
            buttonVariants({ variant: "ghost", size: "sm" }),
            "rounded-full px-3 text-[13px] text-muted-foreground aria-[current]:bg-card aria-[current]:text-foreground aria-[current]:shadow-[var(--shadow-border)]",
          )}
        >
          {s.label}
        </a>
      ))}
    </nav>
  );
}

/** The category links, each with its count. On a phone they are in the filters drawer. */
export function CategoryLinks({ categories }: { categories: CategoryFilter[] }) {
  return (
    <nav aria-label="Listing categories" className="hide-scrollbar -mx-4 overflow-x-auto px-4 sm:-mx-8 sm:px-8">
      <ul className="flex w-max gap-1.5 border-b pb-4">
        {categories.map((c) => (
          <li key={c.id}>
            <a
              href={c.href}
              aria-current={c.current ? "page" : undefined}
              className={cn(
                buttonVariants({ variant: c.current ? "default" : "outline" }),
                "h-9 rounded-full px-3.5 text-[13px]",
              )}
            >
              {c.label}
              <span className={cn("tabular-nums", c.current ? "opacity-60" : "text-muted-foreground")}>{c.count}</span>
            </a>
          </li>
        ))}
      </ul>
    </nav>
  );
}

/** One row in the filters drawer: a link with a check when it is the current choice. */
export function FilterRow({ href, label, count, current }: { href: string; label: string; count?: number; current: boolean }) {
  return (
    <a
      href={href}
      aria-current={current ? "true" : undefined}
      className={cn(buttonVariants({ variant: "ghost" }), "h-11 w-full justify-between px-3 text-[15px] font-normal")}
    >
      <span className="flex items-center gap-2">
        <Check aria-hidden="true" className={cn("size-4", current ? "opacity-100" : "opacity-0")} />
        {label}
      </span>
      {count !== undefined ? <span className="tabular-nums text-muted-foreground">{count}</span> : null}
    </a>
  );
}
