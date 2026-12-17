// The public picker and the owner dashboard with a fake `@pylonsync/react`.
// Bun shares a module mock between test files, so both pages are tested here
// with one fake: `slots` is the live BookedSlot set, and `answer` answers
// each server call.
import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { BookingRow } from "../lib/booking";

type Call = { name: string; args: Record<string, unknown> };
const calls: Call[] = [];
let slots: Array<{ id: string; serviceSlug: string; startsAt: string; endsAt: string }> = [];
let answer: (call: Call) => Promise<unknown> = async () => null;

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: slots, loading: false, error: null }) },
  Link: ({ href, children, ...rest }: { href: string; children?: React.ReactNode }) => (
    <a href={href} {...rest}>
      {children}
    </a>
  ),
  callFn: (name: string, args: Record<string, unknown> = {}) => {
    const call = { name, args };
    calls.push(call);
    return answer(call);
  },
}));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: unknown }) => children,
  useAuth: () => ({ signOut: async () => {} }),
}));

const { BookingWidget } = await import("../app/(marketing)/booking-widget");
const { DashboardView } = await import("../app/dashboard/dashboard-view");

afterEach(() => {
  cleanup();
  calls.length = 0;
  slots = [];
});

test("locks the time and keeps the details while a booking request runs", async () => {
  // One booked time far ahead, so the picker does not ask for demo data.
  slots = [{ id: "b1", serviceSlug: "x", startsAt: "2099-01-01T10:00:00Z", endsAt: "2099-01-01T11:00:00Z" }];
  let finish: (value: unknown) => void = () => {};
  answer = ({ name }) => (name === "createBooking" ? new Promise((resolve) => (finish = resolve)) : Promise.resolve(null));
  render(<BookingWidget />);
  const buttons = (group: string) => Array.from(screen.getByRole("group", { name: group }).querySelectorAll("button"));
  // The second open day has every time free.
  fireEvent.click(buttons("Day")[1]);
  const times = () => buttons("Time").filter((b) => !b.disabled);
  fireEvent.click(times()[0]);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Confirm booking" }));
  await waitFor(() => expect(calls.filter((c) => c.name === "createBooking")).toHaveLength(1));

  // Another time cannot be chosen, and the form keeps its details and its pending state.
  fireEvent.click(buttons("Time")[1]);
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.submit(screen.getByRole("button", { name: "Booking…" }).closest("form")!);
  expect(calls.filter((c) => c.name === "createBooking")).toHaveLength(1);

  finish({ ok: true });
  expect(await screen.findByRole("button", { name: /Book another/ })).toBeDefined();
});

const pending: BookingRow = {
  id: "k1",
  serviceSlug: "haircut",
  startsAt: "2099-06-02T15:00:00.000Z",
  endsAt: "2099-06-02T15:45:00.000Z",
  customerName: "Customer One",
  customerEmail: "one@example.com",
  customerPhone: null,
  status: "pending",
  createdAt: "2099-06-01T12:00:00.000Z",
};

test("closes the booking sheet when a reload is refused", async () => {
  let owner = true;
  answer = async ({ name }) => {
    if (name === "bookingSummaryForOwner") {
      return owner
        ? { authorized: true, counts: { upcoming: 1, pending: 1, past: 0, cancelled: 0 }, today: 0, nextWeekUsd: 0 }
        : { authorized: false };
    }
    if (name === "bookingsForOwner") {
      return owner ? { authorized: true, tab: "upcoming", rows: [pending], next: null } : { authorized: false };
    }
    if (name === "confirmBooking") throw new Error("The session ended.");
    return null;
  };
  render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  const sheet = await screen.findByRole("dialog");

  // The owner signs out in another tab. The confirm fails and the reload is refused.
  owner = false;
  fireEvent.click(within(sheet).getByRole("button", { name: "Confirm" }));
  expect(await screen.findByText("Only the owner can see bookings")).toBeDefined();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});
