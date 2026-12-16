import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
    render(<MessageRow message={sent} head name="Maya Chen" isSelf={false} animate={false} onDelete={async () => {}} />);
    expect(screen.getByText("Maya Chen")).toBeDefined();
    expect(screen.getByText("Ship it on Friday")).toBeDefined();
  });

  test("has no actions on another person's message", () => {
    render(<MessageRow message={sent} head name="Maya Chen" isSelf={false} animate={false} onDelete={async () => {}} />);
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
        onDelete={async () => {}}
      />,
    );
    expect(screen.getByText("Sending")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Message actions" })).toBeNull();
  });

  test("Delete asks first, then reports the message id", async () => {
    const onDelete = mock(async (_id: string) => {});
    render(<MessageRow message={sent} head name="You" isSelf animate={false} onDelete={onDelete} />);
    fireEvent.click(screen.getByRole("button", { name: "Message actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete message" }));
    expect(await screen.findByText("Delete this message?")).toBeDefined();
    expect(onDelete).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onDelete).toHaveBeenCalledWith("m1"));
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
