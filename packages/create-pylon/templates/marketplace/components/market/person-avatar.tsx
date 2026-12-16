import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { initials } from "@/client/market";
import { cn } from "@/lib/utils";

/** A person's initials in a neutral circle. */
export function PersonAvatar({ name, className }: { name: string; className?: string }) {
  return (
    <Avatar aria-hidden="true" className={cn("size-9", className)}>
      <AvatarFallback className="bg-muted text-xs font-semibold text-muted-foreground">{initials(name)}</AvatarFallback>
    </Avatar>
  );
}
