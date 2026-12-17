// The joined view of every social row: who liked, saved, and follows what,
// and each post with what a screen shows about it. Pure, so a test builds it
// from fixtures and the components take its output as props.

import {
  countBy,
  followingOf,
  groupBy,
  newestFirst,
  type Comment,
  type Follow,
  type Like,
  type Post,
  type Profile,
  type Save,
} from "./social";
import type { PendingMarks } from "./mark-queue";

export interface SocialRows {
  profiles: Profile[];
  posts: Post[];
  likes: Like[];
  comments: Comment[];
  follows: Follow[];
  saves: Save[];
}

/**
 * Every row, indexed for the screens. `me` is the signed-in user id.
 * `pending` holds the likes and saves that `me` asked for and the rows do not
 * show yet (lib/mark-queue.ts). They count as done.
 */
export function indexSocial(
  rows: SocialRows,
  me: string | null,
  loading = false,
  pending: PendingMarks = new Map(),
) {
  const profileByUser = new Map(rows.profiles.map((p) => [p.userId, p]));
  const profileByUsername = new Map(rows.profiles.map((p) => [p.username, p]));
  const posts = newestFirst(rows.posts);
  const myLikes = new Set(rows.likes.filter((l) => l.userId === me).map((l) => l.postId));
  return {
    me,
    myProfile: me ? (profileByUser.get(me) ?? null) : null,
    loading,
    profiles: rows.profiles,
    posts,
    follows: rows.follows,
    profileByUser,
    profileByUsername,
    likeCount: withPending(countBy(rows.likes, (l) => l.postId), myLikes, pending, "Like"),
    commentsByPost: groupBy(newestFirst(rows.comments).reverse(), (c) => c.postId),
    postsByAuthor: groupBy(posts, (p) => p.authorId),
    followerCount: countBy(rows.follows, (f) => f.followingId),
    followingCount: countBy(rows.follows, (f) => f.followerId),
    following: followingOf(rows.follows, me),
    myLikes: applyPending(myLikes, pending, "Like"),
    mySaves: applyPending(new Set(rows.saves.filter((s) => s.userId === me).map((s) => s.postId)), pending, "Save"),
    myFollows: new Map(rows.follows.filter((f) => f.followerId === me).map((f) => [f.followingId, f])),
  };
}

export type Social = ReturnType<typeof indexSocial>;

/** The post ids in `synced`, changed by the pending states of `kind`. */
function applyPending(synced: Set<string>, pending: PendingMarks, kind: string): Set<string> {
  const out = new Set(synced);
  for (const [key, on] of pending) {
    const [k, postId] = key.split(":");
    if (k !== kind || !postId) continue;
    if (on) out.add(postId);
    else out.delete(postId);
  }
  return out;
}

/** Like counts that include the pending likes and unlikes. */
function withPending(counts: Map<string, number>, synced: Set<string>, pending: PendingMarks, kind: string) {
  const out = new Map(counts);
  for (const [key, on] of pending) {
    const [k, postId] = key.split(":");
    if (k !== kind || !postId || on === synced.has(postId)) continue;
    out.set(postId, Math.max(0, (out.get(postId) ?? 0) + (on ? 1 : -1)));
  }
  return out;
}

export interface CommentView {
  id: string;
  text: string;
  createdAt: string;
  username: string;
  author: Profile | undefined;
  /** True when the signed-in user wrote it, so they can delete it. */
  mine: boolean;
}

export interface PostView {
  post: Post;
  author: Profile | undefined;
  username: string;
  likeCount: number;
  liked: boolean;
  saved: boolean;
  mine: boolean;
  /** Oldest first. */
  comments: CommentView[];
  followingAuthor: boolean;
}

/** One post with what every post screen shows about it. */
export function postView(social: Social, post: Post): PostView {
  const author = social.profileByUser.get(post.authorId);
  return {
    post,
    author,
    username: author?.username ?? "unknown",
    likeCount: social.likeCount.get(post.id) ?? 0,
    liked: social.myLikes.has(post.id),
    saved: social.mySaves.has(post.id),
    mine: post.authorId === social.me,
    comments: (social.commentsByPost.get(post.id) ?? []).map((c) => {
      const who = social.profileByUser.get(c.authorId);
      return {
        id: c.id,
        text: c.text,
        createdAt: c.createdAt,
        username: who?.username ?? "unknown",
        author: who,
        mine: c.authorId === social.me,
      };
    }),
    followingAuthor: social.following.has(post.authorId),
  };
}

export interface GridTile {
  post: Post;
  likes: number;
  comments: number;
}

/** Posts as grid tiles with their counts. */
export function gridTiles(social: Social, posts: Post[]): GridTile[] {
  return posts.map((post) => ({
    post,
    likes: social.likeCount.get(post.id) ?? 0,
    comments: social.commentsByPost.get(post.id)?.length ?? 0,
  }));
}

/** A post or a comment that the person asked to delete. */
export type DeleteTarget = { kind: "post" | "comment"; id: string };

/** What a screen does with a post. The app's data layer supplies them. */
export interface PostHandlers {
  onToggleLike: (postId: string) => void;
  /** A like that never removes one: the double tap on a photo. */
  onLike: (postId: string) => void;
  onToggleSave: (postId: string) => void;
  onCopyLink: (postId: string) => void;
  /** Opens the delete confirmation for a post or a comment. */
  onRequestDelete: (target: DeleteTarget) => void;
  onComment: (postId: string, text: string) => Promise<void>;
  onToggleFollow: (userId: string) => void;
}

/** True when `pathname` is the page of post `postId`, with or without a trailing slash. */
export function isPostPath(pathname: string, postId: string): boolean {
  return pathname.replace(/\/+$/, "") === `/p/${postId}`;
}
