import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";
import { useState } from "react";
import * as realReact from "@pylonsync/react";
import * as realClient from "@pylonsync/client";
import { postView, type PostHandlers } from "../lib/social-view";
import type { Like, Post, Save } from "../lib/social";

afterEach(cleanup);

// Record every write. Each function call answers when the test says so. The
// synced rows change only when the test says so, as a replica that catches up
// after the response.
const writes: string[] = [];
/** The user each like or save call named. */
const madeFor: string[] = [];
const answers: ((ok: boolean) => void)[] = [];
const rows: Record<string, unknown[]> = { Profile: [], Post: [], Like: [], Comment: [], Follow: [], Save: [] };
let rowsChanged = () => {};
let userId = "u1";
// The ids the server answers with: a like or save row is `l-<postId>` or
// `s-<postId>` (as `like()` and `save()` below), and an unlike or unsave
// deletes that row.
mock.module("@pylonsync/react", () => ({
  ...realReact,
  callFn: (name: string, args: { postId: string; userId: string }) => {
    writes.push(name);
    madeFor.push(args.userId);
    const id = `${name.includes("like") ? "l" : "s"}-${args.postId}`;
    const result = name.startsWith("un") ? { deleted: [id] } : { id };
    return new Promise((resolve, reject) =>
      answers.push((ok) => (ok ? resolve(result) : reject(new Error("offline")))),
    );
  },
  // A plain object: reading the real `db` starts a sync engine.
  db: {
    useQuery: (entity: string) => ({ data: rows[entity] ?? [], loading: false }),
    delete: async (entity: string) => void writes.push(`db.delete ${entity}`),
    insert: async (entity: string) => void writes.push(`db.insert ${entity}`),
  },
}));
mock.module("@pylonsync/client", () => ({ ...realClient, useAuth: () => ({ userId }) }));
const { usePostHandlers, useSocial } = await import("../app/(app)/social-data");
const { PostDialogsProvider } = await import("../components/social/post-dialogs");

const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 0)));
/** Answer the oldest request and let React render what follows. */
const answer = (ok: boolean) =>
  act(async () => {
    answers.shift()!(ok);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
/** A tap, as the browser delivers it: React renders before the next event. */
const tap = (run: () => void) => act(async () => run());
const post = (id: string) => ({ id, authorId: "u2", imageUrl: "/x.jpg", createdAt: "2026-12-01T00:00:00.000Z" }) as Post;
const save = (postId: string) => ({ id: `s-${postId}`, userId: "u1", postId, createdAt: "2026-12-01T00:00:00.000Z" }) as Save;
const like = (postId: string) => ({ id: `l-${postId}`, userId: "u1", postId, createdAt: "2026-12-01T00:00:00.000Z" }) as Like;

/** Set the synced rows and re-render, as a live query does. */
function sync(entity: string, next: unknown[]) {
  rows[entity] = next;
  act(() => rowsChanged());
}

let handlers: PostHandlers | null = null;

/** Shows what the post controls show for `postId`. */
function renderPost(postId: string) {
  function Probe() {
    const [, setTick] = useState(0);
    rowsChanged = () => setTick((n) => n + 1);
    const social = useSocial();
    handlers = usePostHandlers(social);
    const view = postView(social, post(postId));
    return <p>{`saved: ${view.saved}, liked: ${view.liked}, likes: ${view.likeCount}`}</p>;
  }
  rows.Post = [post(postId)];
  render(
    <PostDialogsProvider onDelete={async () => {}}>
      <Probe />
    </PostDialogsProvider>,
  );
}

const shown = () => screen.getByText(/^saved:/).textContent;

test("an unsave and a quick save go to the server in tap order", async () => {
  writes.length = 0;
  rows.Save = [save("p1")];
  renderPost("p1");
  // Two taps in one act, so no render comes between them: the second tap
  // reads the pending state.
  await act(async () => {
    handlers!.onToggleSave("p1");
    handlers!.onToggleSave("p1");
  });
  await settle();
  // The save waits until the unsave is done.
  expect(writes).toEqual(["unsavePost"]);
  await answer(true);
  await settle();
  expect(writes).toEqual(["unsavePost", "savePost"]);
  await answer(true);
  await settle();
});

test("a tap after the response and before the rows catch up toggles from the requested state", async () => {
  writes.length = 0;
  rows.Save = [save("p2")];
  renderPost("p2");
  await tap(() => handlers!.onToggleSave("p2"));
  await settle();
  await answer(true);
  await settle();
  // The response is in. The rows still show the save.
  expect(shown()).toBe("saved: false, liked: false, likes: 0");
  await tap(() => handlers!.onToggleSave("p2"));
  await settle();
  expect(writes).toEqual(["unsavePost", "savePost"]);
  await answer(true);
  await settle();
});

test("the controls show the requested state while it runs, and the synced state after a failure", async () => {
  writes.length = 0;
  rows.Like = [];
  rows.Save = [];
  renderPost("p3");
  expect(shown()).toBe("saved: false, liked: false, likes: 0");
  await tap(() => handlers!.onToggleLike("p3"));
  await settle();
  expect(shown()).toBe("saved: false, liked: true, likes: 1");
  await answer(false);
  await settle();
  expect(shown()).toBe("saved: false, liked: false, likes: 0");
});

test("once the rows show the change, the rows decide again", async () => {
  writes.length = 0;
  rows.Like = [];
  renderPost("p4");
  await tap(() => handlers!.onToggleLike("p4"));
  await settle();
  await answer(true);
  await settle();
  sync("Like", [like("p4")]);
  await settle();
  expect(shown()).toBe("saved: false, liked: true, likes: 1");
  // Another tab removes the like. The screen follows the rows.
  sync("Like", []);
  await settle();
  expect(shown()).toBe("saved: false, liked: false, likes: 0");
});

test("a save and unsave queued by one user still name that user after another user signs in", async () => {
  writes.length = 0;
  madeFor.length = 0;
  rows.Save = [];
  renderPost("p7");
  await act(async () => {
    handlers!.onToggleSave("p7");
    handlers!.onToggleSave("p7");
  });
  await settle();
  userId = "u2";
  act(() => rowsChanged());
  await settle();
  await tap(() => handlers!.onToggleSave("p7"));
  await settle();
  await answer(true);
  await settle();
  // u1's save, u2's save, then u1's unsave, which the server refuses for u2.
  expect(writes).toEqual(["savePost", "savePost", "unsavePost"]);
  expect(madeFor).toEqual(["u1", "u2", "u1"]);
  while (answers.length) {
    await answer(true);
    await settle();
  }
  userId = "u1";
});

test("a pending save of one user does not show for the next user", async () => {
  writes.length = 0;
  rows.Save = [];
  renderPost("p5");
  await tap(() => handlers!.onToggleSave("p5"));
  await settle();
  await answer(true);
  await settle();
  expect(shown()).toBe("saved: true, liked: false, likes: 0");
  // Another account signs in before the save syncs.
  userId = "u2";
  act(() => rowsChanged());
  await settle();
  expect(shown()).toBe("saved: false, liked: false, likes: 0");
  userId = "u1";
});

test("an unsave and a save answered before the rows sync keep the post saved", async () => {
  writes.length = 0;
  rows.Save = [{ ...save("p6"), id: "s-old" }];
  renderPost("p6");
  await act(async () => {
    handlers!.onToggleSave("p6");
    handlers!.onToggleSave("p6");
  });
  await settle();
  await answer(true);
  await settle();
  await answer(true);
  await settle();
  expect(shown()).toBe("saved: true, liked: false, likes: 0");
  // The unsave syncs, then the save.
  sync("Save", []);
  await settle();
  expect(shown()).toBe("saved: true, liked: false, likes: 0");
  sync("Save", [save("p6")]);
  await settle();
  expect(shown()).toBe("saved: true, liked: false, likes: 0");
  // The rows decide again: the next tap unsaves.
  await tap(() => handlers!.onToggleSave("p6"));
  await settle();
  expect(writes).toEqual(["unsavePost", "savePost", "unsavePost"]);
  await answer(true);
  await settle();
});
