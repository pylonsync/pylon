// The public picker and the owner dashboard with a fake `@pylonsync/react`.
// Bun shares a module mock between test files, so both pages are tested here
// with one fake: `slots` is the live BookedSlot set, and `answer` answers
// each server call.
import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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

const { BookingWidget } = await import("../app/(marketing)/booking-widget");
const { DashboardView } = await import("../app/dashboard/dashboard-view");

afterEach(() => {
  cleanup();
  calls.length = 0;
  slots = [];
  toasts.length = 0;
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
  const [first, second] = times();
  fireEvent.click(first);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
  fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
  // Changing the time before booking keeps the details.
  fireEvent.click(second);
  expect(second.getAttribute("aria-pressed")).toBe("true");
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.click(first);
  fireEvent.click(screen.getByRole("button", { name: "Confirm booking" }));
  await waitFor(() => expect(calls.filter((c) => c.name === "createBooking")).toHaveLength(1));

  // Another time cannot be chosen, and the form keeps its details and its pending state.
  fireEvent.click(second);
  expect(first.getAttribute("aria-pressed")).toBe("true");
  expect(second.getAttribute("aria-pressed")).toBe("false");
  // The service and the day cannot change either.
  const pressed = (group: string) => buttons(group).findIndex((b) => b.getAttribute("aria-pressed") === "true");
  const service = pressed("Service");
  fireEvent.click(buttons("Day")[2]);
  fireEvent.click(buttons("Service")[service === 0 ? 1 : 0]);
  expect(pressed("Day")).toBe(1);
  expect(pressed("Service")).toBe(service);
  expect(first.getAttribute("aria-pressed")).toBe("true");
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Ana");
  fireEvent.submit(screen.getByRole("button", { name: "Booking…" }).closest("form")!);
  expect(calls.filter((c) => c.name === "createBooking")).toHaveLength(1);

  finish({ ok: true });
  fireEvent.click(await screen.findByRole("button", { name: /Book another/ }));
  // The next booking starts with empty details.
  fireEvent.click(times()[0]);
  expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("");
  expect((screen.getByLabelText("Email") as HTMLInputElement).value).toBe("");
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

const summary = (nextWeekUsd: number) => ({
  authorized: true,
  counts: { upcoming: 1, pending: 1, past: 0, cancelled: 0 },
  today: 0,
  nextWeekUsd,
});

test("shows only the newest counts when two loads overlap, and loads them again for a tab", async () => {
  const waiting: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "bookingSummaryForOwner") return new Promise((resolve) => waiting.push(resolve));
    if (name === "bookingsForOwner") return Promise.resolve({ authorized: true, tab: "upcoming", rows: [pending], next: null });
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(1));
  waiting[0](summary(100));
  expect(await screen.findByText("$100")).toBeDefined();

  // Two slot changes start two loads. The older one answers last.
  slots = [{ id: "s1", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(2));
  slots = [];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(waiting).toHaveLength(3));
  waiting[2](summary(300));
  expect(await screen.findByText("$300")).toBeDefined();
  waiting[1](summary(200));
  await new Promise((r) => setTimeout(r, 20));
  expect(screen.queryByText("$200")).toBeNull();

  // Opening a tab reads its rows now, so the counts load again with them.
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Past/ }));
  fireEvent.click(screen.getByRole("tab", { name: /Past/ }));
  await waitFor(() => expect(waiting).toHaveLength(4));
});

test("reads the booking in the sheet by id when it leaves the loaded rows", async () => {
  let rows = [pending];
  answer = async ({ name }) => {
    if (name === "bookingSummaryForOwner") return summary(0);
    if (name === "bookingsForOwner") return { authorized: true, tab: "upcoming", rows, next: null };
    if (name === "bookingForOwner") return { authorized: true, booking: { ...pending, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  const sheet = await screen.findByRole("dialog");
  expect(within(sheet).getByRole("button", { name: "Confirm" })).toBeDefined();

  // Another tab cancels the booking. The live update reloads the list without it.
  rows = [];
  slots = [{ id: "s2", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.some((c) => c.name === "bookingForOwner" && c.args.bookingId === "k1")).toBe(true));
  await waitFor(() => expect(within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" })).toBeNull());
});

test("loads the counts and the open tab again on the clock, with no live change", async () => {
  // Keep the dashboard's one-minute timer, so the test runs it by hand.
  const realSetInterval = globalThis.setInterval;
  let tick: () => void = () => {};
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    if (ms === 60_000) tick = fn;
    return realSetInterval(() => {}, 1 << 30);
  }) as typeof setInterval;
  try {
    answer = async ({ name }) => {
      if (name === "bookingSummaryForOwner") return summary(2);
      if (name === "bookingsForOwner") return { authorized: true, tab: "upcoming", rows: [pending], next: null };
      return null;
    };
    render(<DashboardView email="owner@example.com" />);
    await screen.findByRole("button", { name: "Customer One" });
    const count = (name: string) => calls.filter((c) => c.name === name).length;
    const before = { summary: count("bookingSummaryForOwner"), list: count("bookingsForOwner") };

    // A booking ends, which changes no booked slot. The next tick moves it to Past.
    act(() => tick());
    await waitFor(() => expect(count("bookingSummaryForOwner")).toBeGreaterThan(before.summary));
    await waitFor(() => expect(count("bookingsForOwner")).toBeGreaterThan(before.list));
  } finally {
    globalThis.setInterval = realSetInterval;
  }
});

test("list changes during a read of the booking in the sheet do not drop its answer", async () => {
  let rows = [pending];
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "bookingSummaryForOwner") return Promise.resolve(summary(0));
    if (name === "bookingsForOwner") return Promise.resolve({ authorized: true, tab: "upcoming", rows, next: null });
    if (name === "bookingForOwner") return new Promise((resolve) => reads.push(resolve));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  const lists = () => calls.filter((c) => c.name === "bookingsForOwner").length;
  // The booking leaves the list, and the sheet reads it by id.
  rows = [];
  slots = [{ id: "s1", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // Three more list changes arrive while the read runs. They do not start more reads.
  const listsBefore = lists();
  slots = [{ id: "s2", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 0));
  slots = [{ id: "s3", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 1));
  slots = [{ id: "s4", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(lists()).toBeGreaterThan(listsBefore + 2));
  expect(reads).toHaveLength(1);
  // The read answers with the cancelled booking. The sheet shows it.
  await act(async () => reads[0]({ authorized: true, booking: { ...pending, status: "cancelled" } }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) === null;
  await waitFor(() => expect(actionGone()).toBe(true));
  // The changes during the read start one more read, and no other.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1]({ authorized: true, booking: { ...pending, status: "cancelled" } }));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(2);
  expect(actionGone()).toBe(true);
});
test("the sheet and the cancel dialog share one read of the booking, and a failed read closes both", async () => {
  let rows = [pending];
  answer = async ({ name }) => {
    if (name === "bookingSummaryForOwner") return summary(0);
    if (name === "bookingsForOwner") return { authorized: true, tab: "upcoming", rows, next: null };
    if (name === "bookingForOwner") throw new Error("The network is down.");
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel booking" }));
  await screen.findByRole("alertdialog");
  // The booking leaves the list while the sheet and the cancel dialog show it.
  rows = [];
  slots = [{ id: "s5", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(calls.filter((c) => c.name === "bookingForOwner")).toHaveLength(1);
  expect(toasts).toEqual(["The booking did not load"]);
});

test("a refused or failed read of the booking in the sheet closes the sheet", async () => {
  for (const outcome of ["refused", "failed"] as const) {
    let rows = [pending];
    answer = async ({ name }) => {
      if (name === "bookingSummaryForOwner") return summary(0);
      if (name === "bookingsForOwner") return { authorized: true, tab: "upcoming", rows, next: null };
      if (name === "bookingForOwner") {
        if (outcome === "failed") throw new Error("The network is down.");
        return { authorized: false };
      }
      return null;
    };
    const view = render(<DashboardView email="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
    await screen.findByRole("dialog");
    rows = [];
    slots = [{ id: `s-${outcome}`, serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
    expect(toasts).toEqual(outcome === "failed" ? ["The booking did not load"] : []);
    cleanup();
    toasts.length = 0;
    slots = [];
  }
});

test("a cancelled booking leaves the cancel dialog, so later reloads do not read it", async () => {
  let rows = [pending];
  let cancelled = false;
  answer = async ({ name }) => {
    // After the cancel, the summary loads more slowly than the list.
    if (name === "bookingSummaryForOwner") {
      if (cancelled) await new Promise((r) => setTimeout(r, 50));
      return summary(0);
    }
    if (name === "bookingsForOwner") return { authorized: true, tab: "upcoming", rows, next: null };
    if (name === "cancelBooking") {
      rows = [];
      cancelled = true;
      return null;
    }
    if (name === "bookingForOwner") return { authorized: true, booking: { ...pending, status: "cancelled" } };
    return null;
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  const sheet = await screen.findByRole("dialog");
  fireEvent.click(within(sheet).getByRole("button", { name: "Cancel booking" }));
  const confirm = await screen.findByRole("alertdialog");
  fireEvent.click(within(confirm).getByRole("button", { name: "Cancel booking" }));
  await waitFor(() => expect(document.querySelector('[role="alertdialog"]') === null).toBe(true));
  // The owner closes the sheet. Nothing is open now.
  fireEvent.click(within(await screen.findByRole("dialog")).getAllByRole("button", { name: "Close" })[0]);
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  const reads = () => calls.filter((c) => c.name === "bookingForOwner").length;
  const before = reads();
  slots = [{ id: "s9", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((c) => c.name === "bookingsForOwner").length).toBeGreaterThan(2));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads()).toBe(before);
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
      if (name === "bookingSummaryForOwner") return Promise.resolve(summary(0));
      if (name === "bookingsForOwner") {
        return new Promise((resolve) => {
          releaseList = () => resolve({ authorized: true, tab: "upcoming", rows: [pending], next: null });
        });
      }
      return Promise.resolve(null);
    };
    render(<DashboardView email="owner@example.com" />);
    const lists = () => calls.filter((c) => c.name === "bookingsForOwner").length;
    await waitFor(() => expect(lists()).toBe(1));
    // The first load is slow. Two ticks pass while it runs.
    act(() => tick());
    act(() => tick());
    await new Promise((r) => setTimeout(r, 20));
    expect(lists()).toBe(1);
    await act(async () => releaseList());
    expect(await screen.findByRole("button", { name: "Customer One" })).toBeDefined();
  } finally {
    globalThis.setInterval = realSetInterval;
  }
});

// Detail reads for the booking in the sheet: `reads` holds one settle
// function per bookingForOwner-style read, so the test decides when and how
// each read ends.
function detailFake(rowsRef: { rows: typeof pending[] }) {
  const reads: Array<{ ok: (value: unknown) => void; fail: (err: Error) => void }> = [];
  answer = ({ name }) => {
    const rows = rowsRef.rows;
    if (name === "bookingSummaryForOwner") return Promise.resolve(summary(0));
    if (name === "bookingsForOwner") return Promise.resolve({ authorized: true, tab: "upcoming", rows, next: null });
    if (name === "bookingForOwner") return new Promise((ok, fail) => reads.push({ ok, fail }));
    return Promise.resolve(null);
  };
  return reads;
}

test("a read of the booking that started before a confirm does not undo it", async () => {
  const ref = { rows: [pending] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  // The booking leaves the list, and a read of it starts.
  ref.rows = [];
  slots = [{ id: "x1", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The owner acts while the read runs. The action succeeds.
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Confirm" }));
  const actionGone = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) === null;
  await waitFor(() => expect(calls.some((x) => x.name === "confirmBooking")).toBe(true));
  await waitFor(() => expect(actionGone()).toBe(true));
  // The read answers with the status from before the action. The sheet keeps the new status.
  await act(async () => reads[0].ok({ authorized: true, booking: pending }));
  await new Promise((r) => setTimeout(r, 20));
  expect(actionGone()).toBe(true);
  // A new read starts, and its answer shows.
  await waitFor(() => expect(reads).toHaveLength(2));
  await act(async () => reads[1].ok({ authorized: true, booking: { ...pending, status: "confirmed" } }));
  expect(actionGone()).toBe(true);
});

test("a failed read of the booking is ignored once the list has the booking again", async () => {
  const ref = { rows: [pending] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  slots = [{ id: "x2", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The next list load has the booking again. Then the read fails.
  const lists = calls.filter((x) => x.name === "bookingsForOwner").length;
  ref.rows = [pending];
  slots = [{ id: "x3", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "bookingsForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(document.querySelector('[role="dialog"]') === null).toBe(false);
  expect(toasts).toEqual([]);
});

test("a failed read of the booking ends the reads, with no queued read after it", async () => {
  const ref = { rows: [pending] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  slots = [{ id: "x4", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // A list change while the read runs queues one more read.
  const lists = calls.filter((x) => x.name === "bookingsForOwner").length;
  slots = [{ id: "x5", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "bookingsForOwner").length).toBeGreaterThan(lists));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await waitFor(() => expect(document.querySelector('[role="dialog"]') === null).toBe(true));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts).toEqual(["The booking did not load"]);
});

test("the sheet keeps the newest list status when the booking leaves the list again", async () => {
  const ref = { rows: [pending] };
  const reads = detailFake(ref);
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  const relist = async (rows: typeof pending[], slot: string) => {
    const lists = calls.filter((x) => x.name === "bookingsForOwner").length;
    ref.rows = rows;
    slots = [{ id: slot, serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
    view.rerender(<DashboardView email="owner@example.com" />);
    await waitFor(() => expect(calls.filter((x) => x.name === "bookingsForOwner").length).toBeGreaterThan(lists));
    await new Promise((r) => setTimeout(r, 20));
  };
  const confirmShown = () => within(screen.getByRole("dialog")).queryByRole("button", { name: "Confirm" }) !== null;
  // The booking leaves the list, and a read of it starts.
  await relist([], "y1");
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the booking again, confirmed in another tab.
  await relist([{ ...pending, status: "confirmed" }], "y2");
  expect(confirmShown()).toBe(false);
  // The read answers with the status from before. The list status stays.
  await act(async () => reads[0].ok({ authorized: true, booking: pending }));
  // The booking leaves the list again. The sheet keeps the confirmed status.
  await relist([], "y3");
  expect(confirmShown()).toBe(false);
});

test("a refused read of the booking loads the dashboard again, also when the list has the booking again", async () => {
  const ref = { rows: [pending] };
  let owner = true;
  const reads: Array<(value: unknown) => void> = [];
  answer = ({ name }) => {
    if (name === "bookingSummaryForOwner") return Promise.resolve(owner ? summary(0) : { authorized: false });
    if (name === "bookingsForOwner")
      return Promise.resolve(owner ? { authorized: true, tab: "upcoming", rows: ref.rows, next: null } : { authorized: false });
    if (name === "bookingForOwner") return new Promise((ok) => reads.push(ok));
    return Promise.resolve(null);
  };
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  slots = [{ id: "z1", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  // The list has the booking again. Then the owner signs out in another tab, and the read is refused.
  const lists = calls.filter((x) => x.name === "bookingsForOwner").length;
  ref.rows = [pending];
  slots = [{ id: "z2", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(calls.filter((x) => x.name === "bookingsForOwner").length).toBeGreaterThan(lists));
  await new Promise((r) => setTimeout(r, 20));
  owner = false;
  await act(async () => reads[0]({ authorized: false }));
  await waitFor(() => expect(screen.queryByText("Only the owner can see bookings") !== null).toBe(true));
});

test("a confirm that ends after the dashboard closes starts no more reads of the booking", async () => {
  const ref = { rows: [pending] };
  const reads = detailFake(ref);
  const base = answer;
  let confirmed: (value: unknown) => void = () => {};
  answer = (call) => (call.name === "confirmBooking" ? new Promise((ok) => (confirmed = ok)) : base(call));
  const view = render(<DashboardView email="owner@example.com" />);
  fireEvent.click(await screen.findByRole("button", { name: "Customer One" }));
  await screen.findByRole("dialog");
  ref.rows = [];
  slots = [{ id: "w1", serviceSlug: "haircut", startsAt: pending.startsAt, endsAt: pending.endsAt }];
  view.rerender(<DashboardView email="owner@example.com" />);
  await waitFor(() => expect(reads).toHaveLength(1));
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Confirm" }));
  await waitFor(() => expect(calls.some((x) => x.name === "confirmBooking")).toBe(true));
  // The owner leaves the dashboard. Then the confirm succeeds and the read fails.
  view.unmount();
  await act(async () => confirmed(null));
  await act(async () => reads[0].fail(new Error("The network is down.")));
  await new Promise((r) => setTimeout(r, 20));
  expect(reads).toHaveLength(1);
  expect(toasts.includes("The booking did not load")).toBe(false);
});
