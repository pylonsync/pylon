"use client";

import { useEffect, useMemo, useSyncExternalStore } from "react";
import { callFn, db, uploadFile, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import type { Comment, Follow, Like, Post, Profile, Save } from "@/lib/social";
import { indexSocial, isPostPath, type DeleteTarget, type PostHandlers, type Social } from "@/lib/social-view";
import { copyText, usePostDialogs } from "@/components/social/post-dialogs";
import { createMarkQueue, type MarkKind, type MarkResult } from "@/lib/mark-queue";

const FUNCTIONS = {
  Like: { on: "likePost", off: "unlikePost" },
  Save: { on: "savePost", off: "unsavePost" },
} as const;

// One queue for the tab: the requests for a post go out in tap order. Each
// request names the user who tapped, and the server refuses it when another
// user is signed in (lib/post-mark.ts).
const marks = createMarkQueue((owner, kind, postId, on) =>
  callFn<MarkResult>(FUNCTIONS[kind][on ? "on" : "off"], { postId, userId: owner }),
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
  const marksVersion = useSyncExternalStore(marks.subscribe, marks.version, marks.version);

  // A like or save that the replica now holds is no longer pending.
  useEffect(() => {
    marks.release(userId ?? null, (kind, postId) =>
      (kind === "Like" ? likes.data : saves.data)
        .filter((row) => row.userId === userId && row.postId === postId)
        .map((row) => row.id),
    );
  }, [marksVersion, likes.data, saves.data, userId]);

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
        marks.pending(userId ?? null),
      ),
    // marksVersion changes whenever marks.pending() does.
    [userId, profiles.data, posts.data, posts.loading, likes.data, comments.data, follows.data, saves.data, marksVersion],
  );
}

/**
 * The writes behind every post control.
 *
 * - Likes and saves go through `likePost`/`unlikePost` and
 *   `savePost`/`unsavePost`, one request at a time per post (lib/mark-queue.ts).
 *   The next tap toggles from the state the last tap asked for, which is
 *   also what the screen shows.
 *   The functions take the post's lock, and `likePost`/`savePost` check that the post exists.
 * - Comments go through `addComment`, which also checks the length.
 * - Follows write rows directly. The policies in app.ts check the ids.
 */
export function usePostHandlers(social: Social): PostHandlers {
  const dialogs = usePostDialogs();
  return {
    onToggleLike(postId) {
      const me = social.me;
      if (!me) return;
      const liked = isOn(me, "Like", postId, social.myLikes);
      background(liked ? "The like did not change" : "The like did not save", () =>
        marks.set(me, "Like", postId, !liked),
      );
    },
    onLike(postId) {
      const me = social.me;
      if (!me || isOn(me, "Like", postId, social.myLikes)) return;
      background("The like did not save", () => marks.set(me, "Like", postId, true));
    },
    onToggleSave(postId) {
      const me = social.me;
      if (!me) return;
      const saved = isOn(me, "Save", postId, social.mySaves);
      if (saved) {
        background("The post is still saved", async () => {
          await marks.set(me, "Save", postId, false);
          toast("Removed from saved");
        });
      } else {
        background("The post did not save", async () => {
          await marks.set(me, "Save", postId, true);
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

/**
 * The state the person sees for a like or a save. The pending state comes
 * first: a handler can run before the screen re-renders with it.
 */
function isOn(me: string, kind: MarkKind, postId: string, shown: ReadonlySet<string>): boolean {
  return marks.pending(me).get(`${kind}:${postId}`) ?? shown.has(postId);
}

/** A write nothing waits for. A failure shows as a toast. */
function background(title: string, action: () => Promise<unknown>) {
  void reportFailure(title, action).catch(() => {});
}
