import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SidebarProvider } from "../components/ui/sidebar";
import { ChatSidebar, type ChatSidebarProps } from "../components/chat/chat-sidebar";
import { Composer } from "../components/chat/composer";
import { Markdown } from "../components/chat/markdown";
import { AssistantMessage } from "../components/chat/message";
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
    onRename: async () => {},
    onDelete: async () => {},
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

test("renaming a chat opens a dialog and saves the trimmed title", async () => {
  const onRename = mock(async (_id: string, _title: string) => {});
  renderSidebar({ onRename });
  fireEvent.click(screen.getByRole("button", { name: "Actions for Today chat" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Rename" }));
  const field = (await screen.findByLabelText("Title")) as HTMLInputElement;
  expect(field.value).toBe("Today chat");
  fireEvent.change(field, { target: { value: "  Trip plan  " } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(onRename).toHaveBeenCalledWith("a", "Trip plan"));
});

test("a failed rename keeps the dialog open with the error", async () => {
  renderSidebar({
    onRename: async () => {
      throw new Error("The title is empty.");
    },
  });
  fireEvent.click(screen.getByRole("button", { name: "Actions for Today chat" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Rename" }));
  fireEvent.change(await screen.findByLabelText("Title"), { target: { value: "x" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText("The title is empty.")).toBeDefined();
});

test("deleting a chat asks first", async () => {
  const onDelete = mock(async (_id: string) => {});
  renderSidebar({ onDelete });
  fireEvent.click(screen.getByRole("button", { name: "Actions for Today chat" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText("Delete this chat?")).toBeDefined();
  expect(onDelete).not.toHaveBeenCalled();
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(onDelete).toHaveBeenCalledWith("a"));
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
