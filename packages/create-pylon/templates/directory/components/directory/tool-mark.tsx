import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { monogram } from "@/lib/directory";

/**
 * A tool's mark: its initials on a neutral square. The name is next to it, so
 * screen readers skip it.
 */
export function ToolMark({ name }: { name: string }) {
  return (
    <Avatar aria-hidden="true" size="lg" className="rounded-md after:rounded-md">
      <AvatarFallback className="rounded-md font-mono text-xs font-semibold">
        {monogram(name).letters}
      </AvatarFallback>
    </Avatar>
  );
}
