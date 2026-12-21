"use client";

import { Link } from "@pylonsync/react";
import { Bookmark, Heart, MessageCircle, Send } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { plural } from "@/lib/social";
import type { PostView } from "@/lib/social-view";

/** Like, comment, copy link, and save, in one row. */
export function PostActions({
  view,
  onToggleLike,
  onToggleSave,
  onCopyLink,
  onComment,
}: {
  view: PostView;
  onToggleLike: () => void;
  onToggleSave: () => void;
  onCopyLink: () => void;
  /** Focus the comment box. Without it, Comment opens the post page. */
  onComment?: () => void;
}) {
  const icon = "size-6";
  return (
    <div className="-mx-2 flex items-center">
      <Button
        variant="ghost"
        size="icon-lg"
        aria-label={view.liked ? "Unlike" : "Like"}
        aria-pressed={view.liked}
        onClick={onToggleLike}
      >
        <Heart
          className={cn(icon, "transition-transform active:scale-90", view.liked && "fill-like text-like")}
          strokeWidth={view.liked ? 2 : 1.75}
        />
      </Button>
      {onComment ? (
        <Button variant="ghost" size="icon-lg" aria-label="Comment" onClick={onComment}>
          <MessageCircle className={cn(icon, "-scale-x-100")} strokeWidth={1.75} />
        </Button>
      ) : (
        <Button variant="ghost" size="icon-lg" aria-label="Comment" render={<Link href={`/p/${view.post.id}`} />}>
          <MessageCircle className={cn(icon, "-scale-x-100")} strokeWidth={1.75} />
        </Button>
      )}
      <Button variant="ghost" size="icon-lg" aria-label="Copy link" onClick={onCopyLink}>
        <Send className={icon} strokeWidth={1.75} />
      </Button>
      <Button
        variant="ghost"
        size="icon-lg"
        className="ml-auto"
        aria-label={view.saved ? "Remove from saved" : "Save"}
        aria-pressed={view.saved}
        onClick={onToggleSave}
      >
        <Bookmark className={cn(icon, view.saved && "fill-current")} strokeWidth={1.75} />
      </Button>
    </div>
  );
}

/** "12 likes", or a prompt when nobody has liked the post. */
export function LikesLine({ count }: { count: number }) {
  if (count === 0) return <p className="text-sm text-muted-foreground">Be the first to like this</p>;
  return <p className="text-sm font-semibold">{plural(count, "like")}</p>;
}
