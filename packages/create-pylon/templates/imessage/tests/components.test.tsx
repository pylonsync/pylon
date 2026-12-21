import { afterEach, describe, expect, mock, test } from "bun:test";
import type { ReactNode } from "react";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SidebarProvider } from "../components/ui/sidebar";
import { ContactPanel } from "../components/contact-panel";
import { ContactsView, type ContactRowView } from "../components/contacts-view";
import { ThreadComposer } from "../components/thread-composer";

afterEach(cleanup);

// The components take data as props and report changes through callbacks;
// app/console.tsx owns `db`. Views with a page header need the sidebar context.
const inShell = (ui: ReactNode) => render(<SidebarProvider>{ui}</SidebarProvider>);

const contacts: ContactRowView[] = [
  {
    id: "c1",
    name: "Maya Chen",
    handle: "+15125550100",
    status: "allowed",
    optedOut: false,
    lastMessageAt: null,
    demo: false,
    conversationHref: "/?c=v1",
  },
  {
    id: "c2",
    name: null,
    handle: "+15125550199",
    status: "unknown",
    optedOut: false,
    lastMessageAt: null,
    demo: true,
    conversationHref: null,
  },
];

describe("ContactsView", () => {
  test("shows a tab per status with its count, and the allowed contacts first", () => {
    inShell(<ContactsView contacts={contacts} onAdd={async () => {}} onStatus={() => {}} />);
    const tabs = screen.getByRole("tablist", { name: "Allowlist status" });
    expect(within(tabs).getByRole("tab", { name: /Allowed\s*1/ })).toBeDefined();
    expect(within(tabs).getByRole("tab", { name: /Requests\s*1/ })).toBeDefined();
    expect(screen.getByText("Maya Chen")).toBeDefined();
  });

  test("Add contact opens a dialog that reports the handle and name", async () => {
    const onAdd = mock(async (_handle: string, _name: string) => {});
    inShell(<ContactsView contacts={contacts} onAdd={onAdd} onStatus={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Add contact" }));
    fireEvent.change(await screen.findByLabelText("Phone or email"), { target: { value: " +15125550123 " } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Theo" } });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    await waitFor(() => expect(onAdd).toHaveBeenCalledWith("+15125550123", "Theo"));
  });

  test("the add dialog shows the server's error and stays open", async () => {
    inShell(
      <ContactsView
        contacts={contacts}
        onAdd={async () => {
          throw new Error("That is not a phone number or email.");
        }}
        onStatus={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Add contact" }));
    fireEvent.change(await screen.findByLabelText("Phone or email"), { target: { value: "nope" } });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    expect(await screen.findByText("That is not a phone number or email.")).toBeDefined();
  });
});

describe("ContactPanel", () => {
  const base = {
    name: "Maya Chen",
    handle: "+15125550100",
    status: "allowed" as const,
    optedOut: false,
    unanswered: 0,
    reminders: [],
    run: null,
    activity: [],
    onStatus: () => {},
    onRequestRename: () => {},
    onAnswerNow: () => {},
    onCancelReminder: async () => {},
  };

  test("deleting a note asks first", async () => {
    const onDeleteNote = mock(async (_id: string) => {});
    render(
      <ContactPanel
        {...base}
        notes={[{ id: "n1", text: "Allergic to peanuts", createdAt: "2026-09-01T10:00:00Z" }]}
        onDeleteNote={onDeleteNote}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Actions for note: Allergic to peanuts" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete note" }));
    expect(await screen.findByText("Delete this note?")).toBeDefined();
    expect(onDeleteNote).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onDeleteNote).toHaveBeenCalledWith("n1"));
  });

  test("picking a status reports it", () => {
    const onStatus = mock((_s: string) => {});
    render(<ContactPanel {...base} notes={[]} onDeleteNote={async () => {}} onStatus={onStatus} />);
    fireEvent.click(screen.getByRole("button", { name: "Blocked" }));
    expect(onStatus).toHaveBeenCalledWith("blocked");
  });

  test("offers to answer unanswered texts", () => {
    const onAnswerNow = mock(() => {});
    render(<ContactPanel {...base} unanswered={2} notes={[]} onDeleteNote={async () => {}} onAnswerNow={onAnswerNow} />);
    fireEvent.click(screen.getByRole("button", { name: "Answer 2 unanswered texts" }));
    expect(onAnswerNow).toHaveBeenCalled();
  });
});

describe("ThreadComposer", () => {
  test("Enter sends the trimmed text and clears the field", async () => {
    const onSend = mock(async (_text: string) => {});
    render(<ThreadComposer name="Maya" disabled={false} onSend={onSend} />);
    const field = screen.getByLabelText("Message") as HTMLTextAreaElement;
    fireEvent.change(field, { target: { value: "  on my way  " } });
    fireEvent.keyDown(field, { key: "Enter" });
    await waitFor(() => expect(onSend).toHaveBeenCalledWith("on my way"));
    await waitFor(() => expect(field.value).toBe(""));
  });

  test("a failed send keeps the text and shows the error", async () => {
    render(
      <ThreadComposer
        name="Maya"
        disabled={false}
        onSend={async () => {
          throw new Error("The relay is offline.");
        }}
      />,
    );
    const field = screen.getByLabelText("Message") as HTMLTextAreaElement;
    fireEvent.change(field, { target: { value: "hello" } });
    fireEvent.keyDown(field, { key: "Enter" });
    expect(await screen.findByText("The relay is offline.")).toBeDefined();
    expect(field.value).toBe("hello");
  });

  test("is off when the contact texted STOP", () => {
    render(<ThreadComposer name="Maya" disabled onSend={async () => {}} />);
    expect((screen.getByLabelText("Message") as HTMLTextAreaElement).disabled).toBe(true);
    expect(screen.getByPlaceholderText("This person texted STOP")).toBeDefined();
  });
});
