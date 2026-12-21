import type { ReactNode } from "react";
import { CircleCheck, CircleDashed, CircleX } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { statusLabel } from "@/lib/requests";

const ICON: Record<string, ReactNode> = {
  pending: <CircleDashed />,
  approved: <CircleCheck />,
  rejected: <CircleX />,
};

/** The status of a request: an icon and a word on a neutral badge. */
export function StatusLabel({ status }: { status: string }) {
  return (
    <Badge variant="outline" className="gap-1 text-muted-foreground [&>svg]:text-foreground">
      {ICON[status] ?? null}
      {statusLabel(status)}
    </Badge>
  );
}
