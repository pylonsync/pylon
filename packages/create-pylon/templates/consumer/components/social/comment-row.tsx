"use client";

import { Link } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { timeAgo } from "@/lib/social";
import type { CommentView } from "@/lib/social-view";
import { PersonAvatar } from "./person-avatar";
import { RichText } from "./rich-text";

/** A comment (or the caption) with its author, time, and Delete for your own. */
export function CommentRow({
  comment,
  onRequestDelete,
}: {
  comment: Pick<CommentView, "username" | "author" | "text" | "createdAt" | "mine">;
  /** Opens the delete confirmation. */
  onRequestDelete?: () => void;
}) {
  return (
    <li className="flex gap-3">
      <Link href={`/u/${comment.username}`} className="shrink-0">
        <PersonAvatar profile={comment.author} />
      </Link>
      <div className="min-w-0 flex-1 text-sm leading-snug">
        <p className="break-words">
          <Link href={`/u/${comment.username}`} className="mr-1.5 font-semibold">
            {comment.username}
          </Link>
          <RichText text={comment.text} />
        </p>
        <div className="mt-1 flex items-center gap-2 text-xs text-muted-foreground">
          <time dateTime={comment.createdAt}>{timeAgo(comment.createdAt)}</time>
          {comment.mine && onRequestDelete ? (
            <Button
              variant="link"
              size="xs"
              className="h-auto p-0 text-xs text-muted-foreground"
              onClick={onRequestDelete}
            >
              Delete
            </Button>
          ) : null}
        </div>
      </div>
    </li>
  );
}
