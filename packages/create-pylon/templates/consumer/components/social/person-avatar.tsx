import { Avatar, AvatarFallback, AvatarImage } from "@/components/ui/avatar";
import { cn } from "@/lib/utils";
import type { Profile } from "@/lib/social";

const SIZES = {
  xs: "size-6",
  sm: "size-8",
  md: "size-11",
  lg: "size-[62px]",
  xl: "size-20 sm:size-[150px]",
} as const;

/**
 * A round profile photo, or the first letter of the name on a neutral circle.
 * `ring` adds the gradient ring for someone who posted in the last 48 hours.
 * The username is next to it on every screen, so screen readers skip it.
 */
export function PersonAvatar({
  profile,
  size = "sm",
  ring = false,
  className,
}: {
  profile: Pick<Profile, "username" | "displayName" | "avatarUrl"> | null | undefined;
  size?: keyof typeof SIZES;
  ring?: boolean;
  className?: string;
}) {
  const letter = (profile?.displayName || profile?.username || "?").trim().charAt(0).toUpperCase();
  const avatar = (
    <Avatar aria-hidden="true" className={cn(SIZES[size], !ring && className)}>
      {profile?.avatarUrl ? <AvatarImage src={profile.avatarUrl} alt="" className="object-cover" /> : null}
      <AvatarFallback className={cn("font-semibold", size === "xl" || size === "lg" ? "text-xl" : "text-xs")}>
        {letter}
      </AvatarFallback>
    </Avatar>
  );
  if (!ring) return avatar;
  return (
    <span className={cn("inline-block shrink-0 rounded-full bg-story-ring p-[2px]", className)}>
      <span className="block rounded-full bg-background p-[2px]">{avatar}</span>
    </span>
  );
}
