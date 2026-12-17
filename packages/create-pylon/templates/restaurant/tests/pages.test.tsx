// The public picker and the owner dashboard with a fake `@pylonsync/react`.
// Bun shares a module mock between test files, so both pages are tested here
// with one fake: `markers` is the live ReservationSlot set, and `answer`
// answers each server call.
import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { BookRow } from "../lib/reservation";

type Call = { name: string; args: Record<string, unknown> };
const calls: Call[] = [];
let markers: Array<{ id: string; startsAt: string }> = [];
let answer: (call: Call) => Promise<unknown> = async () => null;

mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: markers, loading: false, error: null }) },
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

const { ReservationWidget } = await import("../app/(marketing)/reservation-widget");
const { DashboardView } = await import("../app/dashboard/dashboard-view");

afterEach(() => {
  cleanup();
  calls.length = 0;
  markers = [];
});

test("locks the seating and keeps the details while a reservation request runs", async () => {
  // One taken table far ahead, so the picker does not ask for demo data.
  markers = [{ id: "m1", startsAt: "2099-01-01T19:00:00Z" }];
  let finish: (value: unknown) => void = () => {};
  answer = ({ name }) => (name === "createReservation" ? new Promise((resolve) => (finish = resolve)) : Promise.resolve(null));
  render(<ReservationWidget />);
  const buttons = (group: string) => Array.from(screen.getByRole("group", { name: group }).querySelectorAll("button"));
  // The second open day has every seating free.
  fireEvent.click(buttons("Day")[1]);
  fireEvent.click(buttons("Seating").filter((b) => !b.disabled)[0]);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Confirm reservation" }));
  await waitFor(() => expect(calls.filter((c) => c.name === "createReservation")).toHaveLength(1));

  // Another seating cannot be chosen, and the form keeps its details and its pending state.
  fireEvent.click(buttons("Seating")[1]);
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.submit(screen.getByRole("button", { name: "Reserving…" }).closest("form")!);
  expect(calls.filter((c) => c.name === "createReservation")).toHaveLength(1);

  finish({ ok: true });
  expect(await screen.findByRole("button", { name: "Reserve another table" })).toBeDefined();
});

const guest: BookRow = {
  id: "r1",
  startsAt: "2099-06-02T19:00:00.000Z",
  partySize: 2,
  customerName: "Guest One",
  customerEmail: "one@example.com",
  customerPhone: null,
  notes: null,
  status: "pending",
  createdAt: "2099-06-01T12:00:00.000Z",
  tablesTaken: 1,
};
const stats = { tonight: 0, tonightCovers: 0, weekCovers: 2, upcoming: 1, pending: 1 };

test("closes the reservation sheet when a reload is refused", async () => {
  let owner = true;
  answer = async ({ name }) => {
    if (name === "reservationSummaryForOwner") return owner ? { authorized: true, tablesByDay: {}, stats } : { authorized: false };
    if (name === "reservationsForOwner") return owner ? { authorized: true, rows: [guest], next: null } : { authorized: false };
    if (name === "confirmReservation") throw new Error("The session ended.");
    return null;
  };
  render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  const sheet = await screen.findByRole("dialog");

  // The owner signs out in another tab. The confirm fails and the reload is refused.
  owner = false;
  fireEvent.click(within(sheet).getByRole("button", { name: "Confirm" }));
  expect(await screen.findByText("Only the owner can see reservations")).toBeDefined();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});
