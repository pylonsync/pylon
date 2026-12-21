import type { ReactNode } from "react";
import { ImageIcon } from "lucide-react";
import { cn } from "@/lib/utils";

// Presentational pieces for the landing page. They render on the server with
// no client JS. The palette comes from CSS variables that app/layout.tsx sets
// on <html> from lib/site.config.ts.

/** The page column: centered, with side padding. */
export const WRAP = "mx-auto w-full max-w-5xl px-6";

/** A full-width rule between sections, like the rules on a printed price board. */
export function Divider() {
  return <div className="border-t border-ink" />;
}

/**
 * A photo slot. With `src` it shows the photo. Without one it shows a dashed
 * box that names the photo to put there.
 */
export function ImagePlaceholder({
  shape = "landscape",
  title,
  hint,
  src,
  className,
}: {
  shape?: "landscape" | "portrait" | "square";
  /** What the photo shows. It is also the alt text. */
  title: string;
  hint?: string;
  /** A real image. The template ships one under public/images; swap it for yours. */
  src?: string;
  className?: string;
}) {
  const aspect = shape === "portrait" ? "aspect-[4/5]" : shape === "square" ? "aspect-square" : "aspect-[4/3]";
  if (src) {
    return (
      <div className={cn("relative overflow-hidden bg-paper", aspect, className)}>
        <img src={src} alt={title} className="absolute inset-0 size-full object-cover" loading="lazy" />
      </div>
    );
  }
  return (
    <div
      className={cn(
        "relative grid place-items-center overflow-hidden border-2 border-dashed border-ink/30 bg-paper",
        aspect,
        className,
      )}
    >
      <div className="flex flex-col items-center gap-1 px-6 text-center">
        <ImageIcon aria-hidden className="size-7 text-ink/30" />
        <p className="text-[13px] font-medium text-muted-foreground">{title}</p>
        {hint ? <p className="text-[11.5px] leading-snug text-muted-foreground">{hint}</p> : null}
      </div>
    </div>
  );
}

/** A small pill with a pulsing dot. It sits over the hero photo. */
export function LiveBadge({ children }: { children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-2 border border-ink bg-cream px-3 py-1.5 text-[12.5px] font-medium text-ink">
      <LiveDot />
      {children}
    </span>
  );
}

/** A green dot that pulses: the data next to it updates live. */
export function LiveDot() {
  return (
    <span aria-hidden className="relative flex size-2">
      <span className="absolute inline-flex size-2 animate-ping rounded-full bg-green-500/60" />
      <span className="relative inline-flex size-2 rounded-full bg-green-600" />
    </span>
  );
}
