import { CircleCheck } from "lucide-react";
import { Button } from "@/components/ui/button";
import { labelWhen } from "@/lib/labels";

/** Shown after a booking goes through, until the visitor starts another. */
export function BookingConfirmation({
  serviceName,
  startsAt,
  message,
  onBookAnother,
}: {
  serviceName: string;
  startsAt: string;
  message: string;
  onBookAnother: () => void;
}) {
  return (
    <div role="status" className="flex flex-col items-center gap-3 border border-ink bg-paper p-6 text-center">
      <CircleCheck aria-hidden className="size-6 text-brand" />
      <p className="text-[15px] font-semibold">
        {serviceName} · {labelWhen(startsAt)}
      </p>
      <p className="text-sm text-muted-foreground">{message}</p>
      <Button variant="outline" size="sm" className="border-ink" onClick={onBookAnother}>
        Book another time
      </Button>
    </div>
  );
}
