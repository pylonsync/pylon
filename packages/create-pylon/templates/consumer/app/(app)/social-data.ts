"use client";

import { useMemo } from "react";
import { callFn, db, uploadFile, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import type { Comment, Follow, Like, Post, Profile, Save } from "@/lib/social";
import { indexSocial, isPostPath, type DeleteTarget, type PostHandlers, type Social } from "@/lib/social-view";
import { copyText, usePostDialogs } from "@/components/social/post-dialogs";
import { createMarkQueue } from "@/lib/mark-queue";

const FUNCTIONS = {
  Like: { on: "likePost", off: "unlikePost" },
  Save: { on: "savePost", off: "unsavePost" },
} as const;

// One queue for the tab: the requests for a post go out in tap order.
const marks = createMarkQueue((kind, postId, on) =>
  callFn(FUNCTIONS[kind][on ? "on" : "off"], { postId }),
);

/**
 * Everything the screens read, joined once. Each `db.useQuery` is live, so a
 * like, comment, or follow from another tab shows up here without a reload.
 * Fine for a demo-sized network; a large one would query per screen with
 * `where` and `limit` instead of reading every row.
 */
export function useSocial(): Social {
  const { userId } = useAuth();
  const profiles = db.useQuery<Profile>("Profile");
  const posts = db.useQuery<Post>("Post");
  const likes = db.useQuery<Like>("Like");
  const comments = db.useQuery<Comment>("Comment");
  const follows = db.useQuery<Follow>("Follow");
  const saves = db.useQuery<Save>("Save");

  return useMemo(
    () =>
      indexSocial(
        {
          profiles: profiles.data,
          posts: posts.data,
          likes: likes.data,
          comments: comments.data,
          follows: follows.data,
          saves: saves.data,
        },
        userId ?? null,
        posts.loading && posts.data.length === 0,
      ),
    [userId, profiles.data, posts.data, posts.loading, likes.data, comments.data, follows.data, saves.data],
  );
}

/**
 * The writes behind every post control.
 *
 * - Likes and saves go through `likePost`/`unlikePost` and
 *   `savePost`/`unsavePost`, one request at a time per post (lib/mark-queue.ts).
 *   The functions take the post's lock, and `likePost`/`savePost` check that the post exists.
 * - Comments go through `addComment`, which also checks the length.
 * - Follows write rows directly. The policies in app.ts check the ids.
 */
export function usePostHandlers(social: Social): PostHandlers {
  const dialogs = usePostDialogs();
  return {
    onToggleLike(postId) {
      if (!social.me) return;
      const liked = marks.wanted("Like", postId) ?? social.myLikes.has(postId);
      background(liked ? "The like did not change" : "The like did not save", () =>
        marks.set("Like", postId, !liked),
      );
    },
    onLike(postId) {
      if (!social.me || (marks.wanted("Like", postId) ?? social.myLikes.has(postId))) return;
      background("The like did not save", () => marks.set("Like", postId, true));
    },
    onToggleSave(postId) {
      if (!social.me) return;
      const saved = marks.wanted("Save", postId) ?? social.mySaves.has(postId);
      if (saved) {
        background("The post is still saved", async () => {
          await marks.set("Save", postId, false);
          toast("Removed from saved");
        });
      } else {
        background("The post did not save", async () => {
          await marks.set("Save", postId, true);
          toast("Saved", { description: "Your profile shows your saved posts." });
        });
      }
    },
    onCopyLink(postId) {
      const url = `${window.location.origin}/p/${postId}`;
      void copyText(url).then((copied) => (copied ? toast("Link copied") : dialogs.showLink(url)));
    },
    onRequestDelete: dialogs.requestDelete,
    onComment(postId, text) {
      return reportFailure("The comment did not post", async () => {
        await callFn("addComment", { postId, text });
      });
    },
    onToggleFollow(userId) {
      if (!social.me || userId === social.me) return;
      const mine = social.myFollows.get(userId);
      if (mine) background("You still follow this person", () => db.delete("Follow", mine.id));
      else background("The follow did not save", () => db.insert("Follow", { followingId: userId, followerId: social.me }));
    },
  };
}

/** Deletes what the delete confirmation opened for. Rejects after a toast. */
export function useDeleteTarget(): (target: DeleteTarget) => Promise<void> {
  const router = useRouter();
  return (target) =>
    target.kind === "post"
      ? reportFailure("The post was not deleted", async () => {
          await callFn("deletePost", { postId: target.id });
          toast("Post deleted");
          if (isPostPath(window.location.pathname, target.id)) router.push("/");
        })
      : reportFailure("The comment was not deleted", async () => {
          await db.delete("Comment", target.id);
          toast("Comment deleted");
        });
}

/** Upload a photo as public, so every visitor can load it. Returns its URL. */
export async function uploadPublicPhoto(file: File): Promise<string> {
  const photo = await uploadFile(file, { visibility: "public" });
  return photo.url;
}

/** A write nothing waits for. A failure shows as a toast. */
function background(title: string, action: () => Promise<unknown>) {
  void reportFailure(title, action).catch(() => {});
}
