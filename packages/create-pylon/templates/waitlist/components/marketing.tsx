import type { Fact, MockRow } from "@/lib/site.config";

// The parts of the landing page that render on the server only. The colors
// come from the tokens in app/globals.css, which read lib/site.config.ts.

/** The page container: a wide column, left-aligned content. */
export const WRAP = "mx-auto w-full max-w-6xl px-6";

/** Three short facts in a row, with a thin rule above each. */
export function FactList({ items }: { items: Fact[] }) {
  return (
    <ul className="grid gap-x-8 gap-y-10 sm:grid-cols-3">
      {items.map((fact) => (
        <li key={fact.title} className="border-t pt-5">
          <h3 className="font-display text-[17px] font-medium">{fact.title}</h3>
          <p className="mt-2 text-sm leading-relaxed text-muted-foreground">{fact.body}</p>
        </li>
      ))}
    </ul>
  );
}

/**
 * A product window drawn with plain elements: a title bar, a sidebar and task
 * rows. It is a picture, so screen readers skip it. The content comes from
 * `siteConfig.mock`.
 */
export function ProductMock({
  windowTitle,
  sidebar,
  activeSidebarIndex,
  rows,
}: {
  windowTitle: string;
  sidebar: string[];
  activeSidebarIndex: number;
  rows: MockRow[];
}) {
  return (
    <div
      aria-hidden
      className="overflow-hidden rounded-xl border bg-card text-xs text-muted-foreground shadow-[0_40px_80px_-40px_rgb(0_0_0/0.8)]"
    >
      <div className="flex h-9 items-center gap-2 border-b px-3">
        <span className="size-2.5 rounded-full bg-line" />
        <span className="size-2.5 rounded-full bg-line" />
        <span className="size-2.5 rounded-full bg-line" />
        <span className="ml-3 font-display font-medium text-foreground">{windowTitle}</span>
      </div>
      <div className="grid grid-cols-[112px_1fr] sm:grid-cols-[140px_1fr]">
        <div className="border-r py-2">
          {sidebar.map((item, i) => (
            <div
              key={item}
              className={
                i === activeSidebarIndex
                  ? "mx-2 truncate rounded-md bg-muted px-2 py-1.5 text-foreground"
                  : "mx-2 truncate px-2 py-1.5"
              }
            >
              {item}
            </div>
          ))}
        </div>
        <div className="min-w-0 divide-y">
          {rows.map((row) => (
            <div key={row.title} className="flex items-center gap-3 px-3 py-2.5">
              <span
                className={
                  row.done
                    ? "size-3.5 shrink-0 rounded-sm bg-primary"
                    : "size-3.5 shrink-0 rounded-sm border border-muted-foreground/60"
                }
              />
              <span className={row.done ? "truncate line-through" : "truncate text-foreground"}>
                {row.title}
              </span>
              <span className="ml-auto shrink-0 font-mono-ui text-[11px]">{row.tag}</span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
