// The contact details render twice: in a sheet below xl and in a side panel
// at xl. The rename dialog must not belong to either copy, or widening the
// window (which closes the sheet) discards a name the owner is typing.
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { DETAILS_PANEL_QUERY } from "../components/contact-details-sheet";
import { SidebarProvider } from "../components/ui/sidebar";
import type { SettingsView } from "../lib/setup";

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: [], loading: false, synced: true, error: null }) },
  callFn: async () => ({}),
  Link: ({ href, children, ...rest }: { href: string; children?: React.ReactNode }) => (
    <a href={href} {...rest}>
      {children}
    </a>
  ),
}));
mock.module("../app/console", () => ({ call: async () => ({}) }));

const { MessagesScreen } = await import("../app/messages-screen");

type Listener = (event: { matches: boolean }) => void;
let wide = false;
const listeners = new Set<Listener>();
const original = window.matchMedia;

beforeEach(() => {
  wide = false;
  listeners.clear();
  window.matchMedia = ((query: string) => ({
    media: query,
    get matches() {
      return query === DETAILS_PANEL_QUERY ? wide : true;
    },
    addEventListener: (_type: string, fn: Listener) => listeners.add(fn),
    removeEventListener: (_type: string, fn: Listener) => listeners.delete(fn),
  })) as unknown as typeof window.matchMedia;
});

afterEach(() => {
  cleanup();
  window.matchMedia = original;
});

const settings: SettingsView = {
  ownerName: "Jordan",
  timezone: "America/Chicago",
  unknownSenderPolicy: "ignore",
  unknownSenderReply: "Hi",
  rateLimitPerHour: 30,
  paused: false,
};

test("a name typed in the details sheet survives widening the window to xl", async () => {
  render(
    <SidebarProvider>
      <MessagesScreen
        initialConversationId="c1"
        contacts={[{ id: "k1", handle: "+15125550140", status: "allowed" }]}
        conversations={[{ id: "c1", contactId: "k1", handle: "+15125550140" }]}
        loading={false}
        status={null}
        settings={settings}
        onContactStatus={() => {}}
      />
    </SidebarProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Contact details" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Add a name" }));
  fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Maya Chen" } });

  wide = true;
  await act(async () => {
    for (const fn of [...listeners]) fn({ matches: true });
  });
  await new Promise((r) => setTimeout(r, 50));

  const field = screen.getByLabelText("Name") as HTMLInputElement;
  expect(field.value).toBe("Maya Chen");
});
