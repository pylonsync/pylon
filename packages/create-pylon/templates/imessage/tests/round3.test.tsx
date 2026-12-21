// Round 3 review findings: settings saves, the delete-note confirm, and
// answerNow. Each test pins one finding.
import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { ConfirmDialog } from "../components/confirm-dialog";
import { NoteList, type PanelNote } from "../components/contact-notes";
import { SettingsSheet } from "../components/settings-sheet";
import { SetupView } from "../components/setup-view";
import { SidebarProvider } from "../components/ui/sidebar";
import answerNow from "../functions/answerNow";
import { changedSettings, type SettingsView } from "../lib/setup";
import { fakeCtx } from "./fake-ctx";

afterEach(cleanup);

const settings: SettingsView = {
  ownerName: "Jordan",
  timezone: "America/Chicago",
  unknownSenderPolicy: "ignore",
  unknownSenderReply: "Hi",
  rateLimitPerHour: 30,
  paused: false,
};

test("changedSettings returns only the fields that differ", () => {
  expect(changedSettings(settings, settings)).toEqual({});
  expect(changedSettings(settings, { ...settings, ownerName: "Sam", paused: true })).toEqual({
    ownerName: "Sam",
    paused: true,
  });
});

test("a save sends only the edited field, so it does not undo a pause made elsewhere", async () => {
  const onSave = mock(async (_patch: Partial<SettingsView>) => {});
  const view = render(<SettingsSheet open onOpenChange={() => {}} settings={settings} onSave={onSave} />);
  // Another tab pauses the assistant while the sheet is open.
  view.rerender(<SettingsSheet open onOpenChange={() => {}} settings={{ ...settings, paused: true }} onSave={onSave} />);
  fireEvent.change(await screen.findByLabelText("Your name"), { target: { value: "Sam" } });
  fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
  await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
  expect(onSave.mock.calls[0][0]).toEqual({ ownerName: "Sam" });
});

test("a save with no changes sends nothing and closes", async () => {
  const onSave = mock(async (_patch: Partial<SettingsView>) => {});
  const onOpenChange = mock((_open: boolean) => {});
  render(<SettingsSheet open onOpenChange={onOpenChange} settings={settings} onSave={onSave} />);
  fireEvent.click(await screen.findByRole("button", { name: "Save settings" }));
  await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  expect(onSave).not.toHaveBeenCalled();
});

test("the settings cannot be edited before they load", () => {
  render(
    <SidebarProvider>
      <SetupView
        status={null}
        transport={null}
        settings={settings}
        settingsLoaded={false}
        hasDemo={false}
        onSaveSettings={async () => {}}
        onClearDemo={async () => {}}
      />
    </SidebarProvider>,
  );
  expect(screen.getByRole("button", { name: "Edit" }).hasAttribute("disabled")).toBe(true);
  expect(screen.queryByText("Jordan")).toBeNull();
});

test("a resync while the settings sheet is open keeps the unsaved edits", async () => {
  const view = (loaded: boolean) => (
    <SidebarProvider>
      <SetupView
        status={null}
        transport={null}
        settings={settings}
        settingsLoaded={loaded}
        hasDemo={false}
        onSaveSettings={async () => {}}
        onClearDemo={async () => {}}
      />
    </SidebarProvider>
  );
  const { rerender } = render(view(true));
  fireEvent.click(screen.getByRole("button", { name: "Edit" }));
  fireEvent.change(await screen.findByLabelText("Your name"), { target: { value: "Sam" } });
  // A 410 RESYNC_REQUIRED empties the replica: the Settings row is not synced
  // for a moment, then comes back.
  rerender(view(false));
  rerender(view(true));
  await new Promise((r) => setTimeout(r, 50));
  expect((screen.getByLabelText("Your name") as HTMLInputElement).value).toBe("Sam");
});

test("the sample-data confirm says it deletes later content in sample threads", async () => {
  render(
    <SidebarProvider>
      <SetupView
        status={null}
        transport={null}
        settings={settings}
        settingsLoaded
        hasDemo
        onSaveSettings={async () => {}}
        onClearDemo={async () => {}}
      />
    </SidebarProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Remove" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.textContent).toContain("including ones added after setup");
  expect(dialog.textContent).not.toContain("Real texts stay");
});

test("the delete-note confirm says only the saved note is deleted", async () => {
  render(<NoteList notes={[{ id: "n1", text: "Likes tea", createdAt: "2026-09-26T10:00:00Z" }]} onDelete={async () => {}} />);
  fireEvent.click(screen.getByRole("button", { name: "Actions for note: Likes tea" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete note" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.textContent).toContain("deletes the saved note");
  expect(dialog.textContent).not.toContain("forgets");
});

test("a note delete that finishes late does not close the confirm for another note", async () => {
  const notes: PanelNote[] = [
    { id: "n1", text: "Likes tea", createdAt: "2026-09-26T10:00:00Z" },
    { id: "n2", text: "Has a dog", createdAt: "2026-09-26T11:00:00Z" },
  ];
  let finish = () => {};
  const onDelete = mock(() => new Promise<void>((resolve) => (finish = resolve)));
  const view = render(<NoteList notes={notes} onDelete={onDelete} />);
  fireEvent.click(screen.getByRole("button", { name: "Actions for note: Likes tea" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete note" }));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(onDelete).toHaveBeenCalledWith("n1"));
  // The note leaves the list before the call returns, and the owner asks to delete the other one.
  view.rerender(<NoteList notes={[notes[1]]} onDelete={onDelete} />);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  fireEvent.click(screen.getByRole("button", { name: "Actions for note: Has a dog" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete note" }));
  await screen.findByRole("alertdialog");
  await act(async () => finish());
  expect(within(screen.getByRole("alertdialog")).getByText(/Has a dog/)).toBeDefined();
});

test("a long note wraps inside the confirm", async () => {
  const long = "W".repeat(200);
  render(
    <ConfirmDialog
      open
      onOpenChange={() => {}}
      title="Delete this note?"
      description={long}
      confirmLabel="Delete"
      pendingLabel="Deleting…"
      onConfirm={async () => {}}
    />,
  );
  const text = await screen.findByText(long);
  expect(text.className).toContain("[overflow-wrap:anywhere]");
  expect(text.parentElement?.className).toContain("min-w-0");
});

test("answerNow requeues an older inbound text behind newer failed replies", async () => {
  const f = fakeCtx();
  const db = (f.ctx as any).db;
  const contactId = await db.insert("Contact", { handle: "+15125550130", status: "allowed", optedOut: false });
  const conversationId = await db.insert("Conversation", { contactId, handle: "+15125550130" });
  await db.insert("Message", {
    conversationId,
    direction: "in",
    status: "awaiting_setup",
    createdAt: "2026-09-26T09:00:00Z",
  });
  for (let i = 0; i < 25; i++) {
    await db.insert("Message", {
      conversationId,
      direction: "out",
      status: "failed",
      createdAt: `2026-09-26T10:${String(i).padStart(2, "0")}:00Z`,
    });
  }
  const result = await (answerNow as any).handler(f.ctx, { conversationId });
  expect(result.requeued).toBe(1);
  expect(f.scheduled.map((s) => s.fn)).toEqual(["processTurn"]);
});
