import { afterEach, expect, mock, test } from "bun:test";
import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SidebarProvider } from "../components/ui/sidebar";
import { ChatSidebar, type ChatSidebarProps } from "../components/chat/chat-sidebar";
import { Composer } from "../components/chat/composer";
import { ConversationDialogs, type ConversationTarget } from "../components/chat/conversation-dialogs";
import { Markdown } from "../components/chat/markdown";
import { AssistantMessage } from "../components/chat/message";
import { RenameDialog } from "../components/chat/rename-dialog";
import type { ConversationRow } from "../lib/chat";

afterEach(cleanup);

test("Markdown renders code blocks with a copy button and no raw HTML", () => {
  const { container } = render(<Markdown text={"Hi <img src=x onerror=alert(1)>\n\n```ts\nconst a = 1;\n```"} />);
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("pre code")?.textContent).toBe("const a = 1;");
  expect(screen.getByRole("button", { name: "Copy code" })).toBeDefined();
});

test("a missing provider shows setup steps inside the failed reply", () => {
  render(<AssistantMessage content="" status="error" errorCode="LLM_NOT_CONFIGURED" canRegenerate={false} providerConfigured={false} />);
  expect(screen.getByText("Add a model provider key")).toBeDefined();
});

test("the newest reply offers Regenerate", () => {
  let clicked = 0;
  render(<AssistantMessage content="Done." status="done" canRegenerate onRegenerate={() => clicked++} />);
  fireEvent.click(screen.getByRole("button", { name: "Regenerate" }));
  expect(clicked).toBe(1);
});

test("a streaming reply with no text yet shows the writing indicator", () => {
  render(<AssistantMessage content="" status="streaming" canRegenerate={false} />);
  expect(screen.getByRole("status", { name: "Writing a reply" })).toBeDefined();
});

const now = new Date(2026, 8, 26, 12).getTime();
const rows: ConversationRow[] = [
  { id: "a", userId: "u", title: "Today chat", createdAt: new Date(2026, 8, 26, 9).toISOString() },
  { id: "b", userId: "u", title: "Sample", example: true, createdAt: new Date(2026, 8, 25, 9).toISOString() },
];

function renderSidebar(overrides: Partial<ChatSidebarProps> = {}) {
  const props: ChatSidebarProps = {
    conversations: rows,
    currentId: "a",
    now,
    account: { kind: "guest" },
    onSelect: () => {},
    onNew: () => {},
    onAction: () => {},
    onSignIn: () => {},
    onSignOut: () => {},
    ...overrides,
  };
  return render(
    <SidebarProvider>
      <ChatSidebar {...props} />
    </SidebarProvider>,
  );
}

test("the sidebar groups conversations and marks examples", () => {
  renderSidebar();
  expect(screen.getByText("Today")).toBeDefined();
  expect(screen.getByText("Yesterday")).toBeDefined();
  expect(screen.getByText("Example")).toBeDefined();
  expect(screen.getByText("Sign in or create account")).toBeDefined();
});

test("the row menu asks the parent for the rename or delete dialog", async () => {
  const onAction = mock((_action: string, _id: string) => {});
  renderSidebar({ onAction });
  fireEvent.click(screen.getByRole("button", { name: "Actions for Today chat" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Rename" }));
  expect(onAction).toHaveBeenCalledWith("rename", "a");
  fireEvent.click(screen.getByRole("button", { name: "Actions for Today chat" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
  expect(onAction).toHaveBeenCalledWith("delete", "a");
  // The list renders no dialog per row.
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

test("the sidebar is memoized, so a streamed token does not re-render the list", () => {
  expect((ChatSidebar as unknown as { $$typeof: symbol }).$$typeof).toBe(Symbol.for("react.memo"));
});

// Holds the dialog target the way chat-client does.
function Dialogs({
  initial,
  conversations = rows,
  onRename = async () => {},
  onDelete = async () => {},
  onTarget,
}: {
  initial: ConversationTarget | null;
  conversations?: ConversationRow[];
  onRename?: (id: string, title: string) => Promise<void>;
  onDelete?: (id: string) => Promise<void>;
  onTarget?: (set: (t: ConversationTarget | null) => void) => void;
}) {
  const [target, setTarget] = useState<ConversationTarget | null>(initial);
  onTarget?.(setTarget);
  return (
    <ConversationDialogs
      conversations={conversations}
      target={target}
      onTargetChange={setTarget}
      onRename={onRename}
      onDelete={onDelete}
    />
  );
}

test("renaming a chat saves the trimmed title", async () => {
  const onRename = mock(async (_id: string, _title: string) => {});
  render(<Dialogs initial={{ action: "rename", id: "a" }} onRename={onRename} />);
  const field = (await screen.findByLabelText("Title")) as HTMLInputElement;
  expect(field.value).toBe("Today chat");
  fireEvent.change(field, { target: { value: "  Trip plan  " } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(onRename).toHaveBeenCalledWith("a", "Trip plan"));
  await waitFor(() => expect(screen.queryByLabelText("Title")).toBeNull());
});

test("a failed rename keeps the dialog open with the error", async () => {
  render(
    <Dialogs
      initial={{ action: "rename", id: "a" }}
      onRename={async () => {
        throw new Error("The title is empty.");
      }}
    />,
  );
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "x" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText("The title is empty.")).toBeDefined();
});

test("a rename that is saving cannot be dismissed", async () => {
  const onOpenChange = mock((_open: boolean) => {});
  render(<RenameDialog open onOpenChange={onOpenChange} title="Today chat" onSave={() => new Promise(() => {})} />);
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "New" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await screen.findByRole("button", { name: "Saving…" });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  fireEvent.keyDown(screen.getByLabelText("Title"), { key: "Escape" });
  expect(onOpenChange).not.toHaveBeenCalled();
});

test("deleting a chat asks first", async () => {
  const onDelete = mock(async (_id: string) => {});
  render(<Dialogs initial={{ action: "delete", id: "a" }} onDelete={onDelete} />);
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText("Delete this chat?")).toBeDefined();
  expect(onDelete).not.toHaveBeenCalled();
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(onDelete).toHaveBeenCalledWith("a"));
});

test("a long title wraps inside the delete dialog", async () => {
  const long = "W".repeat(120);
  render(<Dialogs initial={{ action: "delete", id: "a" }} conversations={[{ ...rows[0], title: long }]} />);
  const text = await screen.findByText((content) => content.includes(long));
  expect(text.className).toContain("[overflow-wrap:anywhere]");
  expect(text.parentElement?.className).toContain("min-w-0");
});

test("the delete dialog closes when the chat is deleted elsewhere", async () => {
  const view = render(<Dialogs initial={{ action: "delete", id: "a" }} />);
  await screen.findByRole("alertdialog");
  view.rerender(<Dialogs initial={{ action: "delete", id: "a" }} conversations={[rows[1]]} />);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
});

test("a delete that finishes late does not close a dialog for another chat", async () => {
  let finish = () => {};
  let setTarget: (t: ConversationTarget | null) => void = () => {};
  render(
    <Dialogs
      initial={{ action: "delete", id: "a" }}
      onDelete={() => new Promise<void>((resolve) => (finish = resolve))}
      onTarget={(set) => (setTarget = set)}
    />,
  );
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete" }));
  await screen.findByRole("button", { name: "Deleting…" });
  // The user opens the rename dialog for "b" before the delete of "a" returns.
  await act(async () => setTarget({ action: "rename", id: "b" }));
  await screen.findByLabelText("Title");
  await act(async () => finish());
  expect(screen.getByLabelText("Title")).toBeDefined();
});

test("a dialog whose chat leaves the list does not come back with the chat", async () => {
  const view = render(<Dialogs initial={{ action: "rename", id: "a" }} />);
  await screen.findByLabelText("Title");
  // A resync empties the list, then loads it again.
  view.rerender(<Dialogs initial={{ action: "rename", id: "a" }} conversations={[]} />);
  await waitFor(() => expect(screen.queryByLabelText("Title")).toBeNull());
  view.rerender(<Dialogs initial={{ action: "rename", id: "a" }} conversations={rows} />);
  await new Promise((r) => setTimeout(r, 50));
  expect(screen.queryByLabelText("Title")).toBeNull();
});

test("a rename that finishes late does not close a later edit of the same chat", async () => {
  let finish = () => {};
  let setTarget: (t: ConversationTarget | null) => void = () => {};
  const onRename = () => new Promise<void>((resolve) => (finish = resolve));
  const view = render(
    <Dialogs initial={{ action: "rename", id: "a" }} onRename={onRename} onTarget={(set) => (setTarget = set)} />,
  );
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "First" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await screen.findByRole("button", { name: "Saving…" });
  // The chat leaves the list and comes back while the save runs.
  view.rerender(
    <Dialogs initial={null} conversations={[]} onRename={onRename} onTarget={(set) => (setTarget = set)} />,
  );
  await waitFor(() => expect(screen.queryByLabelText("Title")).toBeNull());
  view.rerender(<Dialogs initial={null} onRename={onRename} onTarget={(set) => (setTarget = set)} />);
  // The user starts a new rename of the same chat.
  await act(async () => setTarget({ action: "rename", id: "a" }));
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "Second" } });
  await act(async () => finish());
  expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Second");
});

test("a signed-in account gets a Sign out menu", async () => {
  const onSignOut = mock(() => {});
  renderSidebar({ account: { kind: "user", email: "sam@example.com" }, onSignOut });
  fireEvent.click(screen.getByRole("button", { name: "Account" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Sign out" }));
  expect(onSignOut).toHaveBeenCalled();
});

test("the composer sends on Enter and offers Stop while busy", () => {
  const onSubmit = mock(() => {});
  const onStop = mock(() => {});
  const props = {
    onChange: () => {},
    onSubmit,
    onStop,
    placeholder: "Ask anything",
    model: "x",
    onModelChange: () => {},
  };
  const { rerender } = render(<Composer {...props} value="hello" busy={false} />);
  fireEvent.keyDown(screen.getByLabelText("Message"), { key: "Enter" });
  expect(onSubmit).toHaveBeenCalledTimes(1);
  rerender(<Composer {...props} value="" busy />);
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  expect(onStop).toHaveBeenCalledTimes(1);
});
