"use client";

import { Link } from "@pylonsync/react";
import { cn } from "@/lib/utils";
import { plural, timeAgo } from "@/lib/social";
import type { PostHandlers, PostView } from "@/lib/social-view";
import { CommentForm } from "./comment-form";
import { PersonAvatar } from "./person-avatar";
import { LikesLine, PostActions } from "./post-actions";
import { PostMenu } from "./post-menu";
import { PostPhoto } from "./post-photo";
import { RichText } from "./rich-text";

/** One post in the home feed: the last two comments and a comment box. */
export function PostCard({ view, handlers }: { view: PostView; handlers: PostHandlers }) {
  const { post, username } = view;
  const shown = view.comments.slice(-2);
  return (
    <article className="border-b pb-4 sm:pb-5">
      <header className="flex items-center gap-2.5 px-3 py-3 sm:px-0">
        <Link href={`/u/${username}`}>
          <PersonAvatar profile={view.author} />
        </Link>
        <div className="flex min-w-0 items-baseline gap-1.5 text-sm">
          <Link href={`/u/${username}`} className="truncate font-semibold hover:text-muted-foreground">
            {username}
          </Link>
          <span className="text-muted-foreground">·</span>
          <Link href={`/p/${post.id}`} className="shrink-0 text-muted-foreground hover:underline">
            <time dateTime={post.createdAt}>{timeAgo(post.createdAt)}</time>
          </Link>
        </div>
        <div className="ml-auto">
          <PostMenu
            postId={post.id}
            mine={view.mine}
            onCopyLink={() => handlers.onCopyLink(post.id)}
            onRequestDelete={() => handlers.onRequestDelete({ kind: "post", id: post.id })}
          />
        </div>
      </header>

      <PostPhoto
        post={post}
        onLike={() => handlers.onLike(post.id)}
        className={cn("w-full sm:rounded-sm sm:border", post.shape === "portrait" ? "aspect-[4/5]" : "aspect-square")}
      />

      <div className="px-3 pt-1 sm:px-0">
        <PostActions
          view={view}
          onToggleLike={() => handlers.onToggleLike(post.id)}
          onToggleSave={() => handlers.onToggleSave(post.id)}
          onCopyLink={() => handlers.onCopyLink(post.id)}
        />
        <LikesLine count={view.likeCount} />
        {post.caption ? (
          <p className="mt-1.5 text-sm leading-snug">
            <Link href={`/u/${username}`} className="mr-1.5 font-semibold">
              {username}
            </Link>
            <RichText text={post.caption} />
          </p>
        ) : null}
        {view.comments.length > shown.length ? (
          <Link href={`/p/${post.id}`} className="mt-1.5 block text-sm text-muted-foreground">
            View all {plural(view.comments.length, "comment")}
          </Link>
        ) : null}
        {shown.map((c) => (
          <p key={c.id} className="mt-1 text-sm leading-snug">
            <Link href={`/u/${c.username}`} className="mr-1.5 font-semibold">
              {c.username}
            </Link>
            <RichText text={c.text} />
          </p>
        ))}
        <CommentForm className="mt-1" onSubmit={(text) => handlers.onComment(post.id, text)} />
      </div>
    </article>
  );
}
