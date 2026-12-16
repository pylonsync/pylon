import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { cn } from "@/lib/utils";
import { initials } from "@/lib/names";

/**
 * Initials for a person on a neutral surface. The name is next to the avatar
 * on most screens; where it is not, `label` gives it a tooltip and a name for
 * screen readers.
 */
export function PersonAvatar({
  name,
  size = "default",
  label = false,
  className,
}: {
  name: string;
  size?: "xs" | "sm" | "default" | "lg";
  /** True when no visible name is next to the avatar. */
  label?: boolean;
  className?: string;
}) {
  return (
    <Avatar
      aria-hidden={label ? undefined : true}
      aria-label={label ? name : undefined}
      role={label ? "img" : undefined}
      title={label ? name : undefined}
      size={size === "xs" ? "sm" : size}
      className={cn(size === "xs" && "size-[18px]", className)}
    >
      <AvatarFallback className={cn("font-medium", size === "xs" && "text-[8.5px]")}>
        {initials(name)}
      </AvatarFallback>
    </Avatar>
  );
}

/** A dashed ring for a task with nobody assigned. */
export function EmptyAvatar({ size = "xs" }: { size?: "xs" | "sm" }) {
  return (
    <span
      role="img"
      aria-label="Unassigned"
      title="Unassigned"
      className={cn(
        "inline-flex shrink-0 rounded-full border border-dashed border-muted-foreground/40",
        size === "xs" ? "size-[18px]" : "size-6",
      )}
    />
  );
}
