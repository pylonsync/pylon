import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { PostMenu } from "../components/social/post-menu";
import { Button } from "../components/ui/button";
import { PostDialogsProvider, copyText, usePostDialogs } from "../components/social/post-dialogs";
import type { DeleteTarget } from "../lib/social-view";

afterEach(cleanup);

function Menu({ postId }: { postId: string }) {
  const dialogs = usePostDialogs();
  return (
    <PostMenu
      postId={postId}
      mine
      onCopyLink={() => {}}
      onRequestDelete={() => dialogs.requestDelete({ kind: "post", id: postId })}
    />
  );
}

async function openDelete() {
  fireEvent.click(screen.getByRole("button", { name: "More options" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
  await screen.findByRole("alertdialog");
}

describe("the delete confirmation", () => {
  test("deletes the post it opened for after the page shows another post", async () => {
    const onDelete = mock(async (_target: DeleteTarget) => {});
    const view = render(
      <PostDialogsProvider onDelete={onDelete}>
        <Menu postId="post-a" />
      </PostDialogsProvider>,
    );
    await openDelete();
    view.rerender(
      <PostDialogsProvider onDelete={onDelete}>
        <Menu postId="post-b" />
      </PostDialogsProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onDelete).toHaveBeenCalledTimes(1));
    expect(onDelete.mock.calls[0]?.[0]).toEqual({ kind: "post", id: "post-a" });
  });

  test("stays open while the delete runs after the row goes away", async () => {
    let finish = () => {};
    const onDelete = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    const view = render(
      <PostDialogsProvider onDelete={onDelete}>
        <Menu postId="post-a" />
      </PostDialogsProvider>,
    );
    await openDelete();
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    view.rerender(<PostDialogsProvider onDelete={onDelete}>{null}</PostDialogsProvider>);
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    finish();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  });

  test("a post delete says that the likes, comments and saves go too", async () => {
    render(
      <PostDialogsProvider onDelete={async () => {}}>
        <Menu postId="post-a" />
      </PostDialogsProvider>,
    );
    await openDelete();
    expect(screen.getByText("The photo goes away for everyone. Its likes, comments and saves go away too.")).toBeTruthy();
  });
});

/**
 * Run `action` with `navigator.clipboard` set to `value`, then put it back.
 * Happy DOM defines the clipboard on the prototype, so with no own property
 * before, the temporary one is deleted.
 */
async function withClipboard(value: unknown, action: () => Promise<void>) {
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { value, configurable: true });
  try {
    await action();
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original);
    else delete (navigator as { clipboard?: unknown }).clipboard;
  }
}

describe("copy link", () => {
  test("copyText is false when the browser has no clipboard", async () => {
    await withClipboard(undefined, async () => {
      expect(await copyText("https://example.com/p/1")).toBe(false);
    });
  });

  test("copyText is false when the browser refuses", async () => {
    const writeText = () => Promise.reject(new Error("denied"));
    await withClipboard({ writeText }, async () => {
      expect(await copyText("https://example.com/p/1")).toBe(false);
    });
  });

  test("the tests above leave the browser's clipboard in place", () => {
    expect(Object.getOwnPropertyDescriptor(navigator, "clipboard")).toBeUndefined();
    expect(navigator.clipboard).toBeDefined();
  });

  test("the fallback shows the link in a field the person can select", async () => {
    function Show() {
      const dialogs = usePostDialogs();
      return <Button onClick={() => dialogs.showLink("https://example.com/p/1")}>show</Button>;
    }
    render(
      <PostDialogsProvider onDelete={async () => {}}>
        <Show />
      </PostDialogsProvider>,
    );
    fireEvent.click(screen.getByText("show"));
    const field = (await screen.findByLabelText("Link to the post")) as HTMLInputElement;
    expect(field.value).toBe("https://example.com/p/1");
    expect(field.readOnly).toBe(true);
    expect(field.closest(".select-none")).toBeNull();
  });
});

describe("CreatePostDialog", () => {
  test("the preview keeps the crop's aspect ratio on a short screen", async () => {
    const { CreatePostDialog } = await import("../components/social/create-post-dialog");
    render(<CreatePostDialog open onOpenChange={() => {}} onShare={async () => {}} />);
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    const file = new File(["x"], "photo.jpg", { type: "image/jpeg" });
    fireEvent.change(input, { target: { files: [file] } });
    const image = await screen.findByAltText("The photo to share");
    // A height cap with a full width would squash the crop. The cap is on the width.
    expect(image.className).not.toContain("max-h-");
    expect(image.className).toContain("aspect-square");
    expect(image.className).toContain("max-w-[50vh]");
    fireEvent.click(screen.getByRole("button", { name: "Portrait" }));
    await waitFor(() => expect(image.className).toContain("aspect-[4/5]"));
    expect(image.className).toContain("max-w-[40vh]");
  });
});
