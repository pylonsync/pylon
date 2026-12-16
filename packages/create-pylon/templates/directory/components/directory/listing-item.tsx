import { ArrowUpRight, ChevronUp } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ToolMark } from "@/components/directory/tool-mark";
import { parseTags, type ListingRow } from "@/lib/directory";

/**
 * One listing in the browse list: the vote button, the tool's mark, its name,
 * category, tagline and tags, and a link out.
 */
export function ListingItem({
  listing,
  voted,
  onVote,
}: {
  listing: ListingRow;
  voted: boolean;
  onVote: () => void;
}) {
  const tags = parseTags(listing.tags);
  return (
    <li className="grid grid-cols-[auto_auto_minmax(0,1fr)_auto] items-start gap-3 border-b py-3">
      <VoteButton votes={listing.votes} voted={voted} onVote={onVote} />
      <ToolMark name={listing.name} />
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <a
            href={listing.url}
            target="_blank"
            rel="noopener noreferrer"
            className="text-sm font-semibold hover:text-brand"
          >
            {listing.name}
          </a>
          <span className="font-mono text-xs text-muted-foreground">{listing.category}</span>
          {listing.featured ? <Badge variant="outline">Featured</Badge> : null}
        </div>
        <p className="mt-0.5 text-sm leading-snug text-muted-foreground">{listing.tagline}</p>
        {tags.length > 0 ? (
          <p className="mt-1 font-mono text-xs text-muted-foreground">{tags.join("  ")}</p>
        ) : null}
      </div>
      <Button
        variant="ghost"
        size="icon-sm"
        render={<a href={listing.url} target="_blank" rel="noopener noreferrer" />}
        aria-label={`Open ${listing.name}`}
      >
        <ArrowUpRight />
      </Button>
    </li>
  );
}

/**
 * The upvote control. It shows the live count; after a vote it stays pressed
 * and disabled.
 */
export function VoteButton({
  votes,
  voted,
  onVote,
}: {
  votes: number;
  voted: boolean;
  onVote: () => void;
}) {
  return (
    <Button
      variant="outline"
      onClick={onVote}
      disabled={voted}
      aria-pressed={voted}
      aria-label={voted ? `Upvoted, ${votes} votes` : `Upvote, ${votes} votes`}
      className="h-auto w-11 flex-col gap-0 py-1 font-mono text-xs tabular-nums disabled:opacity-100 aria-pressed:border-brand aria-pressed:text-brand"
    >
      <ChevronUp />
      <span>{votes}</span>
    </Button>
  );
}
