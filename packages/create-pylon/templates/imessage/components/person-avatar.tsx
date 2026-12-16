import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { cn } from "@/lib/utils";
import { initials } from "@/lib/format";

const SIZES = {
  sm: { root: "size-8", text: "text-[12px]" },
  default: { root: "size-10", text: "text-[15px]" },
  lg: { root: "size-16", text: "text-[24px]" },
} as const;

/**
 * A Messages-style monogram: initials on a neutral gray disc. The name is
 * next to it on every screen, so screen readers skip it.
 */
export function PersonAvatar({
  name,
  handle,
  size = "default",
  className,
}: {
  name: string | null | undefined;
  handle: string;
  size?: keyof typeof SIZES;
  className?: string;
}) {
  return (
    <Avatar aria-hidden="true" className={cn(SIZES[size].root, "after:border-0", className)}>
      <AvatarFallback
        className={cn(
          "bg-gradient-to-b from-zinc-400 to-zinc-500 font-semibold text-white shadow-[inset_0_1px_0_rgb(255_255_255/0.25)]",
          SIZES[size].text,
        )}
      >
        {initials(name, handle)}
      </AvatarFallback>
    </Avatar>
  );
}
