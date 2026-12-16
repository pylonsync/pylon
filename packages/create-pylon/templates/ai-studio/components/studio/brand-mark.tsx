import { siteConfig } from "@/lib/site.config";
import { cn } from "@/lib/utils";

/** The brand letter on a square in the brand color. */
export function BrandMark({ className }: { className?: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        "flex size-6 shrink-0 items-center justify-center rounded-[7px] bg-brand text-[13px] font-bold text-white",
        className,
      )}
    >
      {siteConfig.brand.letter}
    </span>
  );
}
