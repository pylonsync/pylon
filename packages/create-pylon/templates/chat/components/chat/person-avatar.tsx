import { Avatar, AvatarBadge, AvatarFallback } from "@/components/ui/avatar";
import { initials } from "@/lib/chat";

/**
 * Initials on a neutral circle, with a dot when the person is online. The
 * name is next to it on every screen, so screen readers skip it. The dot's
 * ring takes `--avatar-ring`, so set it to the color behind the avatar.
 */
export function PersonAvatar({
  name,
  size = "default",
  online,
  className,
}: {
  name: string;
  size?: "sm" | "default" | "lg";
  online?: boolean;
  className?: string;
}) {
  return (
    <Avatar aria-hidden="true" size={size} className={className}>
      <AvatarFallback className="font-semibold tracking-tight">{initials(name)}</AvatarFallback>
      {online ? <AvatarBadge className="bg-online ring-(--avatar-ring,var(--background))" /> : null}
    </Avatar>
  );
}
