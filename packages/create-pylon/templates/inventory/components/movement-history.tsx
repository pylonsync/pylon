import { History } from "lucide-react";
import { Card } from "@/components/ui/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { EmptyState } from "@/components/empty-state";
import { PersonAvatar } from "@/components/person-avatar";
import { DeltaText } from "@/components/delta-text";
import { relativeTime } from "@/lib/format";
import { reasonById, type Movement } from "@/lib/stock";

/**
 * The movements of one product, newest first, each with the level right after
 * it. The balance runs backwards from `quantity`, the level now, which answers
 * the question an audit asks: what did the shelf hold after this?
 */
export function MovementHistory({
  movements,
  quantity,
  actorName,
}: {
  movements: Movement[];
  quantity: number;
  actorName: (id: string | null | undefined) => string | null;
}) {
  const newest = [...movements].sort((a, b) => (b.createdAt ?? "").localeCompare(a.createdAt ?? ""));
  let running = quantity;
  const rows = newest.map((movement) => {
    const after = running;
    running -= Math.trunc(Number(movement.delta) || 0);
    return { movement, after };
  });

  if (rows.length === 0) {
    return (
      <Card>
        <EmptyState
          icon={<History />}
          title="No movements"
          description="Record a movement to add stock. Each movement shows here."
        />
      </Card>
    );
  }

  return (
    <Card className="py-0">
      <Table aria-label="Movement history" className="table-fixed">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead className="w-20 pl-4">Change</TableHead>
            <TableHead>Reason</TableHead>
            <TableHead className="hidden w-40 md:table-cell">By</TableHead>
            <TableHead className="w-20 text-right">After</TableHead>
            <TableHead className="w-24 pr-4 text-right">When</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map(({ movement, after }) => {
            const actor = actorName(movement.actorId) ?? movement.actorName ?? null;
            return (
              <TableRow key={movement.id}>
                <TableCell className="pl-4 font-medium">
                  <DeltaText delta={movement.delta} />
                </TableCell>
                <TableCell className="truncate">
                  {reasonById(movement.reason)?.label ?? movement.reason}
                  {movement.note ? (
                    <span className="block truncate text-xs text-muted-foreground">{movement.note}</span>
                  ) : null}
                </TableCell>
                <TableCell className="hidden md:table-cell">
                  {actor ? (
                    <span className="flex min-w-0 items-center gap-2 text-muted-foreground">
                      <PersonAvatar name={actor} size="sm" />
                      <span className="truncate">{actor}</span>
                    </span>
                  ) : (
                    <span className="text-muted-foreground">—</span>
                  )}
                </TableCell>
                <TableCell className="tabular text-right text-muted-foreground" title="On hand after this movement">
                  {after}
                </TableCell>
                <TableCell className="pr-4 text-right text-muted-foreground">
                  <time dateTime={movement.createdAt ?? undefined}>{relativeTime(movement.createdAt)}</time>
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </Card>
  );
}
