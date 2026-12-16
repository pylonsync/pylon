import { Link } from "@pylonsync/react";
import { SearchX } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";
import { ListingItem } from "@/components/directory/listing-item";
import { ListingSkeleton } from "@/components/directory/listing-skeleton";
import type { ListingRow } from "@/lib/directory";

/**
 * The search results: a loading state, an empty state with the next step, or
 * the list of listings.
 */
export function ListingList({
  listings,
  loading,
  filtered,
  isVoted,
  onVote,
  onClearFilters,
}: {
  listings: ListingRow[];
  loading: boolean;
  /** True when a query or a category limits the results. */
  filtered: boolean;
  isVoted: (listingId: string) => boolean;
  onVote: (listingId: string) => void;
  onClearFilters: () => void;
}) {
  if (loading && listings.length === 0) return <ListingSkeleton />;
  if (listings.length === 0) {
    return (
      <EmptyState
        icon={<SearchX />}
        title="No tools match"
        description={
          filtered ? "Clear the search and the category to see every tool." : "The directory has no tools yet."
        }
        action={
          filtered ? (
            <Button variant="outline" onClick={onClearFilters}>
              Clear filters
            </Button>
          ) : (
            <Button render={<Link href="/submit" />}>Submit a tool</Button>
          )
        }
      />
    );
  }
  return (
    <ul>
      {listings.map((listing) => (
        <ListingItem
          key={listing.id}
          listing={listing}
          voted={isVoted(listing.id)}
          onVote={() => onVote(listing.id)}
        />
      ))}
    </ul>
  );
}
