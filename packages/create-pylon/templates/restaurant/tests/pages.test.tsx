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
// The toast region does not show its text in happy-dom. The fake records the
// title of each toast.
const toasts: string[] = [];
const toast = Object.assign((title: string) => void toasts.push(title), {
  success: (title: string) => void toasts.push(title),
  error: (title: string) => void toasts.push(title),
});
mock.module("@/components/ui/toast", () => ({ toast, Toaster: () => null }));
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
  toasts.length = 0;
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

test("list changes during a read of the reservation in the sheet do not drop its answer", async () => {
  let rows = [guest];
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "reservationSummaryForOwner") return Promise.resolve(summary(2));
    if (name === "reservationsForOwner") return Promise.resolve({ authorized: true, rows, next: null });
    if (name === "reservationForOwner") return new Promise((resolve) => reads.push(resolve));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  const lists = () => calls.filter((c) => c.name === "reservationsForOwner").length;
  // The reservation leaves the list, and the sheet reads it by id.
  rows = [];
  markers = [{ id: "m1", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // Three more list changes arrive while the read runs. They do not start more reads.
  const listsBefore = lists();
  markers = [{ id: "m2", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 0));
  markers = [{ id: "m3", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 1));
  markers = [{ id: "m4", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 2));
  expect(reads).toHaveLength(1);
  // The read answers with the cancelled reservation. The sheet shows it.
  await act(async () => reads[0]({ authorized: true, reservation: { ...guest, status: "cancelled" } }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) === null;
  await waitFor(() => expect(actionGone()).toBe(true));
  // The changes during the read start one more read, and no other.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1]({ authorized: true, reservation: { ...guest, status: "cancelled" } }));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(2);
  expect(actionGone()).toBe(true);
});
test("the sheet and the cancel dialog share one read of the reservation, and a failed read closes both", async () => {
  let rows = [guest];
  answer = async ({ name }) => {
    if (name === "reservationSummaryForOwner") return summary(2);
    if (name === "reservationsForOwner") return { authorized: true, rows, next: null };
    if (name === "reservationForOwner") throw new Error("The network is down.");
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel reservation" }));
  await screen.findByRole("alertdialog");
  // The reservation leaves the list while the sheet and the cancel dialog show it.
  rows = [];
  markers = [{ id: "m5", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(calls.filter((c) => c.name === "reservationForOwner")).toHaveLength(1);
  expect(toasts).toEqual(["The reservation did not load"]);
});

test("a refused or failed read of the reservation in the sheet closes the sheet", async () => {
  for (const outcome of ["refused", "failed"] as const) {
    let rows = [guest];
    answer = async ({ name }) => {
      if (name === "reservationSummaryForOwner") return summary(2);
      if (name === "reservationsForOwner") return { authorized: true, rows, next: null };
      if (name === "reservationForOwner") {
        if (outcome === "failed") throw new Error("The network is down.");
        return { authorized: false };
      }
      return null;
    };
    const view = render(<DashboardView email="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
    await screen.findByRole("dialog");
    rows = [];
    markers = [{ id: `m-${outcome}`, startsAt: guest.startsAt }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
    expect(toasts).toEqual(outcome === "failed" ? ["The reservation did not load"] : []);
    cleanup();
    toasts.length = 0;
    markers = [];
  }
});

test("a cancelled reservation leaves the cancel dialog, so later reloads do not read it", async () => {
  let rows = [guest];
  let cancelled = false;
  answer = async ({ name }) => {
    // After the cancel, the summary loads more slowly than the list.
    if (name === "reservationSummaryForOwner") {
      if (cancelled) await new Promise((r) => setTimeout(r, 50));
      return summary(2);
    }
    if (name === "reservationsForOwner") return { authorized: true, rows, next: null };
    if (name === "cancelReservation") {
      rows = [];
      cancelled = true;
      return null;
    }
    if (name === "reservationForOwner") return { authorized: true, reservation: { ...guest, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel reservation" }));
  const confirm = await screen.findByRole("alertdialog");
  fireEvent.click(within(confirm).getByRole("button", { name: "Cancel reservation" }));
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  // The owner closes the sheet. Nothing is open now.
  fireEvent.click(within(await screen.findByRole("dialog")).getAllByRole("button", { name: "Close" })[0]);
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  const reads = () => calls.filter((c) => c.name === "reservationForOwner").length;
  const lists = () => calls.filter((c) => c.name === "reservationsForOwner").length;
  const before = { reads: reads(), lists: lists() };
  markers = [{ id: "m9", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(before.lists));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads()).toBe(before.reads);
});

test("the clock does not restart a list load that is still running", async () => {
  const realSetInterval = globalThis.setInterval;
  let tick: () => void = () => {};
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    if (ms === 60_000) tick = fn;
    return realSetInterval(() => {}, 1 << 30);
  }) as typeof setInterval;
  try {
    let releaseList: () => void = () => {};
    answer = ({ name }) => {
      if (name === "reservationSummaryForOwner") return Promise.resolve(summary(2));
      if (name === "reservationsForOwner") {
        return new Promise((resolve) => {
          releaseList = () => resolve({ authorized: true, rows: [guest], next: null });
        });
      }
      return Promise.resolve(null);
    };
    render(<DashboardView email="owner@example.com" />);
    const lists = () => calls.filter((c) => c.name === "reservationsForOwner").length;
    await waitFor(() => expect(lists()).toBe(1));
    // The first load is slow. Two ticks pass while it runs.
    act(() => tick());
    act(() => tick());
    await new Promise((r) => setTimeout(r, 20));
    expect(lists()).toBe(1);
    await act(async () => releaseList());
    expect(await screen.findByRole("button", { name: "Guest One" })).toBeDefined();
  } finally {
    globalThis.setInterval = realSetInterval;
  }
});

// Detail reads for the reservation in the sheet: `reads` holds one settle
// function per bookingForOwner-style read, so the test decides when and how
// each read ends.
function detailFake(rowsRef: { rows: typeof guest[] }) {
  const reads: Array<{ ok: (value: unknown) => void; fail: (err: Error) => void }> = [];
  answer = ({ name }) => {
    const rows = rowsRef.rows;
    if (name === "reservationSummaryForOwner") return Promise.resolve(summary(2));
    if (name === "reservationsForOwner") return Promise.resolve({ authorized: true, rows, next: null });
    if (name === "reservationForOwner") return new Promise((ok, fail) => reads.push({ ok, fail }));
    return Promise.resolve(null);
  };
  return reads;
}

test("a read of the reservation that started before a confirm does not undo it", async () => {
  const ref = { rows: [guest] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  // The reservation leaves the list, and a read of it starts.
  ref.rows = [];
  markers = [{ id: "x1", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The owner acts while the read runs. The action succeeds.
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Confirm" }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) === null;
  await waitFor(() => expect(calls.some((x) => x.name === "confirmReservation")).toBe(true));
  await waitFor(() => expect(actionGone()).toBe(true));
  // The read answers with the status from before the action. The sheet keeps the new status.
  await act(async () => reads[0].ok({ authorized: true, reservation: guest }));
  await new Promise((r) => setTimeout(r, 20));
  expect(actionGone()).toBe(true);
  // A new read starts, and its answer shows.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1].ok({ authorized: true, reservation: { ...guest, status: "confirmed" } }));
  expect(actionGone()).toBe(true);
});

test("a failed read of the reservation is ignored once the list has the reservation again", async () => {
  const ref = { rows: [guest] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  markers = [{ id: "x2", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The next list load has the reservation again. Then the read fails.
  const lists = calls.filter((x) => x.name === "reservationsForOwner").length;
  ref.rows = [guest];
  markers = [{ id: "x3", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "reservationsForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(document.querySelector('[role="dialog"]') === null).toBe(false);
  expect(toasts).toEqual([]);
});

test("a failed read of the reservation ends the reads, with no queued read after it", async () => {
  const ref = { rows: [guest] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  markers = [{ id: "x4", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // A list change while the read runs queues one more read.
  const lists = calls.filter((x) => x.name === "reservationsForOwner").length;
  markers = [{ id: "x5", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "reservationsForOwner").length).toBeGreaterThan(lists));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts).toEqual(["The reservation did not load"]);
});

test("the sheet keeps the newest list status when the reservation leaves the list again", async () => {
  const ref = { rows: [guest] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  const relist = async (rows: typeof guest[], slot: string) => {
    const lists = calls.filter((x) => x.name === "reservationsForOwner").length;
    ref.rows = rows;
    markers = [{ id: slot, startsAt: guest.startsAt }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(calls.filter((x) => x.name === "reservationsForOwner").length).toBeGreaterThan(lists));
    await new Promise((r) => setTimeout(r, 20));
  };
  const confirmShown = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) !== null;
  // The reservation leaves the list, and a read of it starts.
  await relist([], "y1");
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the reservation again, confirmed in another tab.
  await relist([{ ...guest, status: "confirmed" }], "y2");
  expect(confirmShown()).toBe(false);
  // The read answers with the status from before. The list status stays.
  await act(async () => reads[0].ok({ authorized: true, reservation: guest }));
  // The reservation leaves the list again. The sheet keeps the confirmed status.
  await relist([], "y3");
  expect(confirmShown()).toBe(false);
});

test("a refused read of the reservation loads the dashboard again, also when the list has the reservation again", async () => {
  const ref = { rows: [guest] };
  let owner = true;
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "reservationSummaryForOwner") return Promise.resolve(owner ? summary(2) : { authorized: false });
    if (name === "reservationsForOwner")
      return Promise.resolve(owner ? { authorized: true, rows: ref.rows, next: null } : { authorized: false });
    if (name === "reservationForOwner") return new Promise((ok) => reads.push(ok));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  markers = [{ id: "z1", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the reservation again. Then the owner signs out in another tab, and the read is refused.
  const lists = calls.filter((x) => x.name === "reservationsForOwner").length;
  ref.rows = [guest];
  markers = [{ id: "z2", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "reservationsForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  owner = false;
  await act(async () => reads[0]({ authorized: false }));
  await waitFor(() => expect(screen.queryByText("Only the owner can see reservations") !== null).toBe(true));
});

test("a confirm that ends after the dashboard closes starts no more reads of the reservation", async () => {
  const ref = { rows: [guest] };
  const reads = detailFake(ref);
  const base = answer;
  let confirmed: (value: unknown) => void = () => {};
  answer = (call) => (call.name === "confirmReservation" ? new Promise((ok) => (confirmed = ok)) : base(call));
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Guest One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  markers = [{ id: "w1", startsAt: guest.startsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Confirm" }));
  await waitFor(() => expect(calls.some((x) => x.name === "confirmReservation")).toBe(true));
  // The owner leaves the dashboard. Then the confirm succeeds and the read fails.
  view.unmount();
  await act(async () => confirmed(null));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts.includes("The reservation did not load")).toBe(false);
});
