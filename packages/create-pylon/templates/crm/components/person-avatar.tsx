import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { cn } from "@/lib/utils";
import { initials } from "@/lib/pipeline";

/**
 * Initials for a person (round) or a company (square). The name is next to
 * it on every screen, so screen readers skip it.
 */
export function PersonAvatar({
  name,
  size = "default",
  shape = "round",
  className,
}: {
  name: string | null | undefined;
  size?: "sm" | "default";
  shape?: "round" | "square";
  className?: string;
}) {
  return (
    <Avatar
      aria-hidden="true"
      size={size}
      className={cn(shape === "square" && "rounded-md after:rounded-md", className)}
    >
      <AvatarFallback className={cn(shape === "square" && "rounded-md")}>
        {initials(name)}
      </AvatarFallback>
    </Avatar>
  );
}
