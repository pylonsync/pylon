import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import * as realReact from "@pylonsync/react";
import { indexSocial, type PostHandlers } from "../lib/social-view";
import type { Save } from "../lib/social";

afterEach(cleanup);

// Record every write. Each function call answers when the test says so; a
// sync write (db.delete) applies at once, as the local replica does.
const writes: string[] = [];
const pending: (() => void)[] = [];
mock.module("@pylonsync/react", () => ({
  ...realReact,
  callFn: (name: string) => {
    writes.push(name);
    return new Promise<void>((resolve) => pending.push(resolve));
  },
  // A plain object: reading the real `db` starts a sync engine.
  db: {
    delete: async (entity: string) => void writes.push(`db.delete ${entity}`),
    insert: async (entity: string) => void writes.push(`db.insert ${entity}`),
  },
}));
const { usePostHandlers } = await import("../app/(app)/social-data");
const { PostDialogsProvider } = await import("../components/social/post-dialogs");

const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 0)));

test("an unsave and a quick save go to the server in tap order", async () => {
  // The synced rows still show the post as saved for both taps.
  const save: Save = { id: "s1", userId: "u1", postId: "p1", createdAt: "2026-12-01T00:00:00.000Z" } as Save;
  const social = indexSocial({ profiles: [], posts: [], likes: [], comments: [], follows: [], saves: [save] }, "u1");
  let handlers: PostHandlers | null = null;
  function Probe() {
    handlers = usePostHandlers(social);
    return null;
  }
  render(
    <PostDialogsProvider onDelete={async () => {}}>
      <Probe />
    </PostDialogsProvider>,
  );
  handlers!.onToggleSave("p1");
  handlers!.onToggleSave("p1");
  await settle();
  // The save waits until the unsave is done.
  expect(writes).toEqual(["unsavePost"]);
  pending.shift()!();
  await settle();
  expect(writes).toEqual(["unsavePost", "savePost"]);
  pending.shift()!();
  await settle();
});
