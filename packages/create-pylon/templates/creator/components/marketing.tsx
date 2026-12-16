import type { ReactNode } from "react";

// Presentational pieces for the marketing pages. All server-rendered, no
// client JS. Colors come from CSS vars set on <html> in app/layout.tsx, which
// read lib/site.config.ts, so re-theming is one edit there.

// One narrow column, left aligned, like a well-set essay page.
export const WRAP = "mx-auto w-full max-w-[40rem] px-6";

// A rule between sections.
export function Divider() {
  return (
    <div className={WRAP}>
      <hr className="border-0 border-t border-rule" />
    </div>
  );
}

// Section heading. One size, one weight, no label above it.
export function SectionTitle({ children }: { children: ReactNode }) {
  return <h2 className="text-[1.5rem] leading-[1.2] font-medium text-ink">{children}</h2>;
}

// Running text: 17.5px with generous leading, the same serif as the headings.
export const PROSE = "text-[17.5px] leading-[1.65] text-ink-2";

// Up to two initials, for an avatar with no photo.
export function initials(name: string): string {
  return name
    .split(/\s+/)
    .filter(Boolean)
    .map((word) => word[0])
    .join("")
    .slice(0, 2)
    .toUpperCase();
}
