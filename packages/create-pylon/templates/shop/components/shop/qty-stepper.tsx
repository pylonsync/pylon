import { Minus, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

/** The quantity of one product in the cart, with a button on each side. */
export function QtyStepper({
  qty,
  max,
  label,
  onDec,
  onInc,
  small,
  disabled = false,
}: {
  qty: number;
  max: number;
  /** The product name, for the button labels. */
  label: string;
  onDec: () => void;
  onInc: () => void;
  small?: boolean;
  disabled?: boolean;
}) {
  const size = small ? "icon-sm" : "icon";
  return (
    <div
      role="group"
      aria-label={`Quantity of ${label}`}
      className={cn(
        "inline-flex shrink-0 items-center rounded-full border border-input",
        small ? "h-9 px-0.5" : "h-10 px-1",
      )}
    >
      <Button variant="ghost" size={size} className="rounded-full" aria-label={`Remove one ${label}`} disabled={disabled} onClick={onDec}>
        <Minus />
      </Button>
      <span aria-label={`${qty} in cart`} className="min-w-7 text-center text-[13.5px] font-medium tabular-nums">
        {qty}
      </span>
      <Button
        variant="ghost"
        size={size}
        className="rounded-full"
        aria-label={`Add one ${label}`}
        disabled={disabled || qty >= max}
        onClick={onInc}
      >
        <Plus />
      </Button>
    </div>
  );
}
