import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { CommentForm } from "../components/social/comment-form";
import { PostCard } from "../components/social/post-card";
import { ProfilePosts } from "../components/social/profile-posts";
import { indexSocial, postView, type PostHandlers } from "../lib/social-view";
import type { Comment, Follow, Like, Post, Profile, Save } from "../lib/social";
import { ConfirmDialog } from "../components/social/confirm-dialog";

afterEach(cleanup);

// Components take data as props and report through callbacks, so a test
// renders them from fixtures with no Pylon server.

const ME = "u_me";
const profiles: Profile[] = [
  { id: "p1", userId: ME, username: "me.here", displayName: "Me" },
  { id: "p2", userId: "u_ana", username: "ana", displayName: "Ana" },
];
const posts: Post[] = [
  { id: "post1", authorId: "u_ana", imageUrl: "/images/posts/a.jpg", caption: "Hi @me.here", createdAt: "2026-09-17T10:00:00Z" },
  { id: "post2", authorId: ME, imageUrl: "/images/posts/b.jpg", createdAt: "2026-09-17T11:00:00Z" },
];
const likes: Like[] = [{ id: "l1", userId: ME, postId: "post1" }];
const comments: Comment[] = [
  { id: "c1", postId: "post1", authorId: ME, text: "first", createdAt: "2026-09-17T10:10:00Z" },
  { id: "c2", postId: "post1", authorId: "u_ana", text: "second", createdAt: "2026-09-17T10:20:00Z" },
  { id: "c3", postId: "post1", authorId: ME, text: "third", createdAt: "2026-09-17T10:30:00Z" },
];
const follows: Follow[] = [{ id: "f1", followerId: ME, followingId: "u_ana" }];
const saves: Save[] = [{ id: "s1", userId: ME, postId: "post1" }];
const social = indexSocial({ profiles, posts, likes, comments, follows, saves }, ME);

function handlers(): PostHandlers {
  return {
    onToggleLike: mock(() => {}),
    onLike: mock(() => {}),
    onToggleSave: mock(() => {}),
    onCopyLink: mock(() => {}),
    onDelete: mock(async () => {}),
    onComment: mock(async () => {}),
    onDeleteComment: mock(async () => {}),
    onToggleFollow: mock(() => {}),
  };
}

describe("indexSocial and postView", () => {
  test("join likes, saves, and comments for the signed-in person", () => {
    const view = postView(social, posts[0]);
    expect(view.username).toBe("ana");
    expect(view.likeCount).toBe(1);
    expect(view.liked).toBe(true);
    expect(view.saved).toBe(true);
    expect(view.mine).toBe(false);
    expect(view.followingAuthor).toBe(true);
    expect(view.comments.map((c) => c.text)).toEqual(["first", "second", "third"]);
    expect(view.comments.map((c) => c.mine)).toEqual([true, false, true]);
  });
});

describe("PostCard", () => {
  test("shows the last two comments and links to the rest", () => {
    render(<PostCard view={postView(social, posts[0])} handlers={handlers()} />);
    expect(screen.queryByText("first")).toBeNull();
    expect(screen.getByText("second")).toBeTruthy();
    expect(screen.getByText("third")).toBeTruthy();
    expect(screen.getByText("View all 3 comments")).toBeTruthy();
    expect(screen.getByText("1 like")).toBeTruthy();
  });

  test("the like and save buttons report the post id and show their state", () => {
    const h = handlers();
    render(<PostCard view={postView(social, posts[0])} handlers={h} />);
    const unlike = screen.getByRole("button", { name: "Unlike" });
    expect(unlike.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(unlike);
    expect(h.onToggleLike).toHaveBeenCalledWith("post1");
    fireEvent.click(screen.getByRole("button", { name: "Remove from saved" }));
    expect(h.onToggleSave).toHaveBeenCalledWith("post1");
  });

  test("a double tap on the photo likes the post", () => {
    const h = handlers();
    const { container } = render(<PostCard view={postView(social, posts[1])} handlers={h} />);
    fireEvent.doubleClick(container.querySelector('img[src="/images/posts/b.jpg"]')!.parentElement!);
    expect(h.onLike).toHaveBeenCalledWith("post2");
  });
});

describe("CommentForm", () => {
  test("posts the trimmed text, then clears the field", async () => {
    const onSubmit = mock(async () => {});
    render(<CommentForm onSubmit={onSubmit} />);
    const field = screen.getByLabelText("Add a comment") as HTMLInputElement;
    expect(screen.queryByRole("button", { name: "Post" })).toBeNull();
    fireEvent.change(field, { target: { value: "  nice  " } });
    fireEvent.click(screen.getByRole("button", { name: "Post" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith("nice"));
    await waitFor(() => expect(field.value).toBe(""));
  });

  test("keeps the text when the comment does not post", async () => {
    const onSubmit = mock(async () => Promise.reject(new Error("Too long.")));
    render(<CommentForm onSubmit={onSubmit} />);
    const field = screen.getByLabelText("Add a comment") as HTMLInputElement;
    fireEvent.change(field, { target: { value: "x" } });
    fireEvent.click(screen.getByRole("button", { name: "Post" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalled());
    await waitFor(() => expect((screen.getByRole("button", { name: "Post" }) as HTMLButtonElement).disabled).toBe(false));
    expect(field.value).toBe("x");
  });
});

describe("ProfilePosts", () => {
  test("someone else's profile has no Saved tab", () => {
    render(<ProfilePosts mine={false} saved={null} posts={[]} />);
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Posts0"]);
    expect(screen.getByText("No posts yet")).toBeTruthy();
  });

  test("your own profile has Posts and Saved tabs with counts", () => {
    const tile = { post: posts[0], likes: 1, comments: 3 };
    render(<ProfilePosts mine saved={[tile]} posts={[]} />);
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Posts0", "Saved1"]);
  });
});

describe("ConfirmDialog", () => {
  const props = { open: true, title: "Delete this?", description: "You cannot undo this." };

  test("closes after the action finishes", async () => {
    const onOpenChange = mock(() => {});
    render(<ConfirmDialog {...props} onOpenChange={onOpenChange} onConfirm={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("stays open when the action throws", async () => {
    const onOpenChange = mock(() => {});
    const onConfirm = mock(async () => {
      throw new Error("No.");
    });
    render(<ConfirmDialog {...props} onOpenChange={onOpenChange} onConfirm={onConfirm} />);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onConfirm).toHaveBeenCalled());
    await waitFor(() => expect((screen.getByRole("button", { name: "Delete" }) as HTMLButtonElement).disabled).toBe(false));
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });
});
