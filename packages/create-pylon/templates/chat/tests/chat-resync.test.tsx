import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useSyncExternalStore, type ReactNode } from "react";

// ChatRoom end to end with an in-memory replica, so a resync can empty and
// refill the query results as the sync engine does.
const rows: Record<string, unknown[]> = { Channel: [], Member: [], Message: [] };
const listeners = new Set<() => void>();
function setRows(next: Partial<Record<string, unknown[]>>) {
  Object.assign(rows, next);
  for (const l of listeners) l();
}
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

mock.module("@pylonsync/react", () => ({
  db: {
    useQuery: (entity: string) => ({ data: useSyncExternalStore(subscribe, () => rows[entity]) }),
    fn: async () => ({ now: "2026-09-26T15:00:00.000Z" }),
    insert: async () => ({}),
  },
  useSyncStatus: () => "connected",
  useRoom: () => ({ peers: [], setPresence: () => {} }),
}));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: ReactNode }) => children,
  useAuth: () => ({ userId: "u1" }),
}));
mock.module("../app/use-presence", () => ({
  usePresence: () => ({ online: [], typingNames: [], onTyping: () => {}, onStopTyping: () => {} }),
}));
mock.module("../app/use-unread", () => ({
  useLastSeen: () => ({ map: {}, mark: () => {} }),
  usePageHidden: () => false,
}));

const { ChatRoom } = await import("../app/chat-client");

afterEach(cleanup);

const channel = { id: "c1", slug: "general", name: "general", topic: "", position: 0 };
const member = { id: "mem1", userId: "u1", name: "Maya Chen" };
const message = { id: "m1", channelId: "c1", authorId: "u1", text: "Ship it on Friday", createdAt: "2026-09-26T15:04:00.000Z" };

test("a full resync does not bring back the delete dialog", async () => {
  setRows({ Channel: [channel], Member: [member], Message: [message] });
  render(<ChatRoom />);
  fireEvent.click(await screen.findByRole("button", { name: "Message actions" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete message" }));
  await screen.findByRole("alertdialog");

  // A full resync clears every query, so the chat shows its skeleton.
  await act(async () => setRows({ Channel: [], Member: [], Message: [] }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  // The same snapshot restores the channel and the message.
  await act(async () => setRows({ Channel: [channel], Member: [member], Message: [message] }));
  await screen.findByText("Ship it on Friday");
  await new Promise((r) => setTimeout(r, 50));
  expect(screen.queryByRole("alertdialog")).toBeNull();
});
