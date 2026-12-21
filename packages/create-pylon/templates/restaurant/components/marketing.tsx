import type { ReactNode } from "react";

// Presentational pieces for the landing page. They render on the server with
// no client JS.

/** A small pill with a pulsing dot. It sits over the hero photo. */
export function LiveBadge({ children }: { children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-2 rounded-full border bg-ink/80 px-3 py-1.5 text-[12.5px] font-medium text-cream backdrop-blur">
      <LiveDot />
      {children}
    </span>
  );
}

/** A dot that pulses: the data next to it updates live. */
export function LiveDot() {
  return (
    <span aria-hidden className="relative flex size-2">
      <span className="absolute inline-flex size-2 animate-ping rounded-full bg-green-500/60" />
      <span className="relative inline-flex size-2 rounded-full bg-green-600" />
    </span>
  );
}
