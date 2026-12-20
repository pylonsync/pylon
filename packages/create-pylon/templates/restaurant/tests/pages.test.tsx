// The public picker and the owner dashboard with a fake `@pylonsync/react`.
// Bun shares a module mock between test files, so both pages are tested here
// with one fake: `markers` is the live ReservationSlot set, and `answer`
// answers each server call.
import { afterEach, expect, mock, setSystemTime, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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
  const free = () => buttons("Seating").filter((b) => !b.disabled);
  const [first, second] = free();
  fireEvent.click(first);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
  // Changing the seating before reserving keeps the details.
  fireEvent.click(second);
  expect(second.getAttribute("aria-pressed")).toBe("true");
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.click(first);
  fireEvent.click(screen.getByRole("button", { name: "Confirm reservation" }));
  await waitFor(() => expect(calls.filter((c) => c.name === "createReservation")).toHaveLength(1));

  // Another seating cannot be chosen, and the form keeps its details and its pending state.
  fireEvent.click(second);
  expect(first.getAttribute("aria-pressed")).toBe("true");
  expect(second.getAttribute("aria-pressed")).toBe("false");
  // The day and the party size cannot change either.
  const pressed = (group: string) => buttons(group).findIndex((b) => b.getAttribute("aria-pressed") === "true");
  const party = pressed("Party");
  fireEvent.click(buttons("Day")[2]);
  fireEvent.click(buttons("Party")[party === 0 ? 1 : 0]);
  expect(pressed("Day")).toBe(1);
  expect(pressed("Party")).toBe(party);
  expect(first.getAttribute("aria-pressed")).toBe("true");
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.submit(screen.getByRole("button", { name: "Reserving…" }).closest("form")!);
  expect(calls.filter((c) => c.name === "createReservation")).toHaveLength(1);

  finish({ ok: true });
  fireEvent.click(await screen.findByRole("button", { name: "Reserve another table" }));
  // The next reservation starts with empty details.
  fireEvent.click(free()[0]);
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("");
  expect((screen.getByLabelText("Email") as HTMLInputElement).value).toBe("");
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

const summary = (weekCovers: number) => ({ authorized: true, tablesByDay: {}, stats: { ...stats, weekCovers } });

test("shows only the newest counts when two loads overlap", async () => {
  const waiting: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "reservationSummaryForOwner") return new Promise((resolve) => waiting.push(resolve));
    if (name === "reservationsForOwner") return Promise.resolve({ authorized: true, rows: [guest], next: null });
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(1));
  waiting[0](summary(101));
  expect(await screen.findByText("101")).toBeDefined();

  // Two marker changes start two loads. The older one answers last.
  markers = [{ id: "m2", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(2));
  markers = [];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(3));
  waiting[2](summary(303));
  expect(await screen.findByText("303")).toBeDefined();
  waiting[1](summary(202));
  await new Promise((r) => setTimeout(r, 20));
  expect(screen.queryByText("202")).toBeNull();
});

test("reads the reservation in the sheet by id when it leaves the loaded rows", async () => {
  let rows = [guest];
  answer = async ({ name }) => {
    if (name === "reservationSummaryForOwner") return summary(2);
    if (name === "reservationsForOwner") return { authorized: true, rows, next: null };
    if (name === "reservationForOwner") return { authorized: true, reservation: { ...guest, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  const sheet = await screen.findByRole("dialog");
  expect(within(sheet).getByRole("button", { name: "Confirm" })).toBeDefined();

  // Another tab cancels the reservation. The live update reloads the day without it.
  rows = [];
  markers = [{ id: "m3", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.some((c) => c.name === "reservationForOwner" && c.args.reservationId === "r1")).toBe(true));
  await waitFor(() => expect(within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" })).toBeNull());
});

test("loads the counts for the new day on the clock, with no change to the markers", async () => {
  // Keep the dashboard's one-minute timer, so the test runs it by hand.
  const realSetInterval = globalThis.setInterval;
  let tick: () => void = () => {};
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    if (ms === 60_000) tick = fn;
    return realSetInterval(() => {}, 1 << 30);
  }) as typeof setInterval;
  try {
    // 23:59 on Wednesday 2026-09-30 in Chicago.
    setSystemTime(new Date("2026-10-01T04:59:00.000Z"));
    answer = async ({ name }) => {
      if (name === "reservationSummaryForOwner") return summary(2);
      if (name === "reservationsForOwner") return { authorized: true, rows: [guest], next: null };
      return null;
    };
    render(<DashboardView email="owner@example.com" />);
    await screen.findByRole("button", { name: "Guest One" });
    const summaries = () => calls.filter((c) => c.name === "reservationSummaryForOwner");
    const lists = () => calls.filter((c) => c.name === "reservationsForOwner").length;
    expect((summaries().at(-1)!.args.today as { key: string }).key).toBe("2026-09-30");
    const listsBefore = lists();

    // Midnight passes. The next tick loads Thursday's counts and the open day again.
    setSystemTime(new Date("2026-10-01T05:01:00.000Z"));
    act(() => tick());
    await waitFor(() => expect((summaries().at(-1)!.args.today as { key: string }).key).toBe("2026-10-01"));
    await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore));
  } finally {
    globalThis.setInterval = realSetInterval;
    setSystemTime();
  }
});
