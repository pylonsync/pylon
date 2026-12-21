// At xl and up the page shows the contact details in a side panel, so the
// sheet must close when the window grows past that width.
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import { ContactDetailsSheet, DETAILS_PANEL_QUERY } from "../components/contact-details-sheet";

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
      return query === DETAILS_PANEL_QUERY && wide;
    },
    addEventListener: (_type: string, fn: Listener) => listeners.add(fn),
    removeEventListener: (_type: string, fn: Listener) => listeners.delete(fn),
  })) as unknown as typeof window.matchMedia;
});

afterEach(() => {
  cleanup();
  window.matchMedia = original;
});

const sheet = (onOpenChange: (open: boolean) => void) => (
  <ContactDetailsSheet open onOpenChange={onOpenChange} description="Maya: allowlist status, notes, and reminders.">
    <p>Details</p>
  </ContactDetailsSheet>
);

test("the open sheet closes when the window reaches xl", async () => {
  const onOpenChange = mock((_open: boolean) => {});
  render(sheet(onOpenChange));
  expect(onOpenChange).not.toHaveBeenCalled();
  wide = true;
  await act(async () => {
    for (const fn of listeners) fn({ matches: true });
  });
  expect(onOpenChange).toHaveBeenCalledWith(false);
});

test("a sheet opened at xl closes at once", () => {
  wide = true;
  const onOpenChange = mock((_open: boolean) => {});
  render(sheet(onOpenChange));
  expect(onOpenChange).toHaveBeenCalledWith(false);
});
