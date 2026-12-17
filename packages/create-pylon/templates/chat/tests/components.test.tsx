import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { DeleteMessageDialog } from "../components/chat/delete-message-dialog";
import { MessageRow } from "../components/chat/message-row";
import { RenameDialog } from "../components/chat/rename-dialog";
import { TypingIndicator } from "../components/chat/typing-indicator";

afterEach(cleanup);

// The components take data as props and report changes through callbacks;
// app/chat-client.tsx owns `db`. So these tests need no mocks.

const sent = {
  id: "m1",
  channelId: "c1",
  authorId: "u1",
  text: "Ship it on Friday",
  createdAt: "2026-09-26T15:04:00.000Z",
};

describe("MessageRow", () => {
  test("shows the author and the text on the first row of a group", () => {
    render(<MessageRow message={sent} head name="Maya Chen" isSelf={false} animate={false} onRequestDelete={() => {}} />);
    expect(screen.getByText("Maya Chen")).toBeDefined();
    expect(screen.getByText("Ship it on Friday")).toBeDefined();
  });

  test("has no actions on another person's message", () => {
    render(<MessageRow message={sent} head name="Maya Chen" isSelf={false} animate={false} onRequestDelete={() => {}} />);
    expect(screen.queryByRole("button", { name: "Message actions" })).toBeNull();
  });

  test("has no actions on a message that is still sending", () => {
    render(
      <MessageRow
        message={{ ...sent, createdAt: null }}
        head
        name="You"
        isSelf
        animate={false}
        onRequestDelete={() => {}}
      />,
    );
    expect(screen.getByText("Sending")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Message actions" })).toBeNull();
  });

  test("Delete message reports the id; the row has no dialog of its own", async () => {
    const onRequestDelete = mock((_id: string) => {});
    render(<MessageRow message={sent} head name="You" isSelf animate={false} onRequestDelete={onRequestDelete} />);
    fireEvent.click(screen.getByRole("button", { name: "Message actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete message" }));
    await waitFor(() => expect(onRequestDelete).toHaveBeenCalledWith("m1"));
    // The parent shows the confirm, so it survives the row leaving the list.
    expect(screen.queryByText("Delete this message?")).toBeNull();
  });

  test("is memoized, so a presence update does not re-render each row", () => {
    expect((MessageRow as unknown as { $$typeof: symbol }).$$typeof).toBe(Symbol.for("react.memo"));
  });
});

describe("DeleteMessageDialog", () => {
  test("waits for the server, then lets the caller close it", async () => {
    let finish = () => {};
    const onConfirm = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<DeleteMessageDialog open onOpenChange={() => {}} onConfirm={onConfirm} />);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(await screen.findByRole("button", { name: "Deleting…" })).toBeDefined();
    finish();
    await waitFor(() => expect(screen.getByRole("button", { name: "Delete" })).toBeDefined());
  });

  test("stays open when the server refuses the delete", async () => {
    const onOpenChange = mock((_open: boolean) => {});
    render(
      <DeleteMessageDialog
        open
        onOpenChange={onOpenChange}
        onConfirm={async () => {
          throw new Error("The message no longer exists.");
        }}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Delete" })).toBeDefined());
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });
});

describe("RenameDialog", () => {
  test("saves the trimmed name and closes", async () => {
    const onSave = mock(async (_name: string) => {});
    const onOpenChange = mock((_open: boolean) => {});
    render(<RenameDialog open currentName="Amber Otter" onOpenChange={onOpenChange} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: "  Maya  " } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSave).toHaveBeenCalledWith("Maya"));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("shows the server's message and stays open when the save fails", async () => {
    const onOpenChange = mock((_open: boolean) => {});
    render(
      <RenameDialog
        open
        currentName="Amber Otter"
        onOpenChange={onOpenChange}
        onSave={async () => {
          throw new Error("Someone in this workspace already uses that name.");
        }}
      />,
    );
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: "Maya Chen" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Someone in this workspace already uses that name.")).toBeDefined();
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  test("does not save the name it already has", () => {
    render(<RenameDialog open currentName="Amber Otter" onOpenChange={() => {}} onSave={async () => {}} />);
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("TypingIndicator", () => {
  test("names the people typing", () => {
    render(<TypingIndicator names={["Maya", "Theo"]} />);
    expect(screen.getByText("Maya and Theo are typing")).toBeDefined();
  });
});
