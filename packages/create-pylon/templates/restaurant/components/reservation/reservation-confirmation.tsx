import { CircleCheck } from "lucide-react";
import { Button } from "@/components/ui/button";
import { labelWhen } from "@/lib/labels";

/** Shown after a reservation goes through, until the guest starts another. */
export function ReservationConfirmation({
  party,
  startsAt,
  message,
  onReserveAnother,
}: {
  party: number;
  startsAt: string;
  message: string;
  onReserveAnother: () => void;
}) {
  return (
    <div role="status" className="flex flex-col items-center gap-3 rounded-xl border bg-card p-6 text-center">
      <CircleCheck aria-hidden className="size-6 text-brand" />
      <p className="text-[15px] font-semibold">
        Table for {party} · {labelWhen(startsAt)}
      </p>
      <p className="text-sm text-muted-foreground">{message}</p>
      <Button variant="outline" size="sm" onClick={onReserveAnother}>
        Reserve another table
      </Button>
    </div>
  );
}
