import { X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { money, type Offer } from "@/client/market";

/** Accept and Decline for one pending offer. Accept opens a confirmation. */
export function OfferRowActions({
  offer,
  busy,
  onAccept,
  onDecline,
}: {
  offer: Offer;
  busy: boolean;
  onAccept: (offer: Offer) => void;
  onDecline: (offer: Offer) => void;
}) {
  return (
    <div className="flex shrink-0 gap-2">
      <Button size="sm" disabled={busy} onClick={() => onAccept(offer)} className="h-9 rounded-full px-3.5">
        Accept
      </Button>
      <Button
        variant="outline"
        size="sm"
        disabled={busy}
        onClick={() => onDecline(offer)}
        aria-label={`Decline ${money(offer.amount)} offer from ${offer.buyerName}`}
        className="h-9 rounded-full px-3"
      >
        <X />
        Decline
      </Button>
    </div>
  );
}
