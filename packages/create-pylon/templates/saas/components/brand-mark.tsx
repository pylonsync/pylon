import { cn } from "@/lib/utils";
import { siteConfig } from "@/lib/site.config";

/** The logo: the brand letter on a dark tile, and the brand name. */
export function BrandMark({
  size = "default",
  showName = true,
  className,
}: {
  size?: "sm" | "default" | "lg";
  showName?: boolean;
  className?: string;
}) {
  return (
    <span className={cn("inline-flex items-center gap-2", className)}>
      <span
        aria-hidden="true"
        className={cn(
          "flex shrink-0 items-center justify-center bg-primary font-bold text-primary-foreground",
          size === "sm" && "size-[22px] rounded-[6px] text-xs",
          size === "default" && "size-6 rounded-[7px] text-[13px]",
          size === "lg" && "size-8 rounded-[9px] text-[15px]",
        )}
      >
        {siteConfig.brand.letter}
      </span>
      {showName ? (
        <span
          className={cn(
            "font-semibold tracking-tight text-foreground",
            size === "lg" ? "text-base" : "text-[15px]",
            size === "sm" && "text-sm",
          )}
        >
          {siteConfig.brand.name}
        </span>
      ) : (
        <span className="sr-only">{siteConfig.brand.name}</span>
      )}
    </span>
  );
}
