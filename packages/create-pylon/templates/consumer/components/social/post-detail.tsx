"use client";

import { Link } from "@pylonsync/react";
import { MessageCircle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { PostHandlers, PostView } from "@/lib/social-view";
import { EmptyState } from "@/components/empty-state";
import { CommentForm } from "./comment-form";
import { CommentRow } from "./comment-row";
import { PersonAvatar } from "./person-avatar";
import { LikesLine, PostActions } from "./post-actions";
import { PostMenu } from "./post-menu";
import { PostPhoto } from "./post-photo";

const COMMENT_INPUT = "post-comment";

/**
 * One post on its own page: the photo beside the caption and every comment
 * from the md breakpoint up, stacked on a phone.
 */
export function PostDetail({
  view,
  canFollow,
  handlers,
}: {
  view: PostView;
  /** Show Follow next to the author: false for your own post or no session. */
  canFollow: boolean;
  handlers: PostHandlers;
}) {
  const { post, username } = view;
  return (
    <article className="flex flex-col overflow-hidden border-y bg-background sm:rounded-md sm:border md:h-[min(86vh,760px)] md:flex-row">
      <PostPhoto
        post={post}
        fit="contain"
        onLike={() => handlers.onLike(post.id)}
        className={cn(
          "bg-black md:h-full md:flex-1",
          post.shape === "portrait" ? "aspect-[4/5] md:aspect-auto" : "aspect-square md:aspect-auto",
        )}
      />
      <div className="flex min-h-0 flex-col md:w-[400px] md:shrink-0 md:border-l">
        <header className="flex items-center gap-3 border-b px-4 py-3">
          <Link href={`/u/${username}`}>
            <PersonAvatar profile={view.author} />
          </Link>
          <Link href={`/u/${username}`} className="text-sm font-semibold hover:text-muted-foreground">
            {username}
          </Link>
          {canFollow ? (
            <>
              <span className="text-muted-foreground">·</span>
              <Button
                variant="link"
                className={cn("h-auto p-0 font-semibold", view.followingAuthor ? "text-foreground" : "text-brand")}
                onClick={() => handlers.onToggleFollow(post.authorId)}
              >
                {view.followingAuthor ? "Following" : "Follow"}
              </Button>
            </>
          ) : null}
          <div className="ml-auto">
            <PostMenu
              postId={post.id}
              mine={view.mine}
              onCopyLink={() => handlers.onCopyLink(post.id)}
              onRequestDelete={() => handlers.onRequestDelete({ kind: "post", id: post.id })}
            />
          </div>
        </header>

        <ul className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          {post.caption ? (
            <CommentRow
              comment={{ username, author: view.author, text: post.caption, createdAt: post.createdAt, mine: false }}
            />
          ) : null}
          {view.comments.map((c) => (
            <CommentRow
              key={c.id}
              comment={c}
              onRequestDelete={() => handlers.onRequestDelete({ kind: "comment", id: c.id })}
            />
          ))}
          {!post.caption && view.comments.length === 0 ? (
            <li className="m-auto">
              <EmptyState icon={<MessageCircle />} title="No comments yet" description="Write the first comment." />
            </li>
          ) : null}
        </ul>

        <div className="border-t px-4 pt-1">
          <PostActions
            view={view}
            onToggleLike={() => handlers.onToggleLike(post.id)}
            onToggleSave={() => handlers.onToggleSave(post.id)}
            onCopyLink={() => handlers.onCopyLink(post.id)}
            onComment={() => document.getElementById(COMMENT_INPUT)?.focus()}
          />
          <LikesLine count={view.likeCount} />
          <time dateTime={post.createdAt} className="mt-1 block pb-3 text-xs text-muted-foreground">
            {new Date(post.createdAt).toLocaleDateString("en-US", { month: "long", day: "numeric", year: "numeric" })}
          </time>
        </div>
        <div className="border-t px-4">
          <CommentForm inputId={COMMENT_INPUT} onSubmit={(text) => handlers.onComment(post.id, text)} />
        </div>
      </div>
    </article>
  );
}
