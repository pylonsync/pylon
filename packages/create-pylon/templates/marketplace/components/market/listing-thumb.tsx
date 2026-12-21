import { listingSrcSet } from "@/lib/catalog";
import { gradient, type Listing } from "@/client/market";
import { cn } from "@/lib/utils";

/** A small listing photo, or the listing's gradient when it has no photo. */
export function ListingThumb({
  listing,
  sizes = "64px",
  className,
}: {
  listing?: Listing;
  sizes?: string;
  className?: string;
}) {
  return (
    <span
      className={cn("relative block shrink-0 overflow-hidden rounded-lg bg-muted", className)}
      style={listing && !listing.imageUrl ? { background: gradient(listing.seed || listing.id) } : undefined}
    >
      {listing?.imageUrl ? (
        // eslint-disable-next-line @next/next/no-img-element
        <img
          src={listing.imageUrl}
          srcSet={listingSrcSet(listing.imageUrl)}
          sizes={sizes}
          alt=""
          loading="lazy"
          className="size-full object-cover"
        />
      ) : null}
      <span aria-hidden="true" className="absolute inset-0 rounded-[inherit] ring-1 ring-inset ring-black/5" />
    </span>
  );
}
