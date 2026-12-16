"use client";

import { useMemo } from "react";
import { callFn, db, uploadFile, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import type { Comment, Follow, Like, Post, Profile, Save } from "@/lib/social";
import { indexSocial, type PostHandlers, type Social } from "@/lib/social-view";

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
 * The writes behind every post control. Likes, saves, and follows write rows
 * directly (the policies in app.ts check the ids); comments go through
 * `addComment`, which checks the length on the server.
 */
export function usePostHandlers(social: Social): PostHandlers {
  const router = useRouter();
  return {
    onToggleLike(postId) {
      const mine = social.myLikes.get(postId);
      if (mine) background("The like did not change", () => db.delete("Like", mine.id));
      else if (social.me) background("The like did not save", () => db.insert("Like", { postId, userId: social.me }));
    },
    onLike(postId) {
      if (social.me && !social.myLikes.has(postId)) {
        background("The like did not save", () => db.insert("Like", { postId, userId: social.me }));
      }
    },
    onToggleSave(postId) {
      const mine = social.mySaves.get(postId);
      if (mine) {
        background("The post is still saved", async () => {
          await db.delete("Save", mine.id);
          toast("Removed from saved");
        });
      } else if (social.me) {
        background("The post did not save", async () => {
          await db.insert("Save", { postId, userId: social.me });
          toast("Saved", { description: "Your profile shows your saved posts." });
        });
      }
    },
    onCopyLink(postId) {
      const url = `${window.location.origin}/p/${postId}`;
      navigator.clipboard
        .writeText(url)
        .then(() => toast("Link copied"))
        .catch(() => toast("Copy this link", { description: url }));
    },
    onDelete(postId) {
      return reportFailure("The post was not deleted", async () => {
        await callFn("deletePost", { postId });
        toast("Post deleted");
        if (window.location.pathname.startsWith("/p/")) router.push("/");
      });
    },
    onComment(postId, text) {
      return reportFailure("The comment did not post", async () => {
        await callFn("addComment", { postId, text });
      });
    },
    onDeleteComment(commentId) {
      return reportFailure("The comment was not deleted", async () => {
        await db.delete("Comment", commentId);
        toast("Comment deleted");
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

/** Upload a photo as public, so every visitor can load it. Returns its URL. */
export async function uploadPublicPhoto(file: File): Promise<string> {
  const photo = await uploadFile(file, { visibility: "public" });
  return photo.url;
}

/** A write nothing waits for. A failure shows as a toast. */
function background(title: string, action: () => Promise<unknown>) {
  void reportFailure(title, action).catch(() => {});
}
