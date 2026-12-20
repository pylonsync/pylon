import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SeatingGrid, type Seating } from "../components/reservation/seating-grid";
import { PartyPicker } from "../components/reservation/party-picker";
import { ReservationForm } from "../components/reservation/reservation-form";
import { SeatingList } from "../components/dashboard/seating-list";
import { CancelReservationDialog } from "../components/dashboard/cancel-reservation-dialog";
import { ReservationSheet } from "../components/dashboard/reservation-sheet";
import { bySeating, dayRange, openDayKeys } from "../lib/reservations-view";
import { weekdayOf } from "../lib/slots";
import { siteConfig } from "../lib/site.config";
import type { BookRow, ReservationRow } from "../lib/reservation";
import { zonedInstant } from "../lib/zoned-time";

afterEach(cleanup);

// The components take data as props and report changes through callbacks,
// because the page containers own `db` and `callFn`. No mocking is needed.

// A time in September 2026 in the restaurant's time zone, so the tests do
// not depend on the zone of the machine that runs them.
const at = (d: number, h: number, m = 0) =>
  new Date(zonedInstant(`2026-09-${String(d).padStart(2, "0")}`, h * 60 + m, siteConfig.reservations.timeZone)!).toISOString();

describe("SeatingGrid", () => {
  const seatings: Seating[] = [
    { startsAt: at(29, 18), remaining: 0, available: false },
    { startsAt: at(29, 18, 30), remaining: 3, available: true },
  ];

  test("shows the tables left and disables a full seating", () => {
    render(<SeatingGrid seatings={seatings} closed={false} selected={null} onSelect={() => {}} />);
    const buttons = within(screen.getByRole("group", { name: "Seating" })).getAllByRole("button");
    expect(buttons[0].getAttribute("aria-label")).toContain("full");
    expect(buttons[0].hasAttribute("disabled") || buttons[0].getAttribute("aria-disabled") === "true").toBe(true);
    expect(screen.getByText("3 left")).toBeDefined();
  });

  test("reports the seating a guest picks", () => {
    const onSelect = mock((_: string) => {});
    render(<SeatingGrid seatings={seatings} closed={false} selected={null} onSelect={onSelect} />);
    fireEvent.click(within(screen.getByRole("group", { name: "Seating" })).getAllByRole("button")[1]);
    expect(onSelect.mock.calls[0][0]).toBe(at(29, 18, 30));
  });

  test("says when the restaurant is closed", () => {
    render(<SeatingGrid seatings={[]} closed selected={null} onSelect={() => {}} />);
    expect(screen.getByText(/Closed that day/)).toBeDefined();
  });
});

describe("PartyPicker", () => {
  test("offers 1 to the largest party and reports a change", () => {
    const onChange = mock((_: number) => {});
    render(<PartyPicker max={6} value={2} onChange={onChange} />);
    expect(screen.getAllByRole("button")).toHaveLength(6);
    fireEvent.click(screen.getByRole("button", { name: "4 guests" }));
    expect(onChange.mock.calls[0][0]).toBe(4);
  });
});

describe("ReservationForm", () => {
  test("asks for a name and an email before it submits", async () => {
    const onSubmit = mock(async () => null);
    render(<ReservationForm party={2} startsAt={at(29, 19)} onChange={() => {}} onSubmit={onSubmit} />);
    fireEvent.submit(screen.getByRole("button", { name: "Confirm reservation" }).closest("form")!);
    expect(await screen.findByText("Enter your name and email.")).toBeDefined();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  test("sends the notes with the guest's details", async () => {
    const onSubmit = mock(async (_: unknown) => null);
    render(<ReservationForm party={2} startsAt={at(29, 19)} onChange={() => {}} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
    fireEvent.change(screen.getByLabelText("Notes (optional)"), { target: { value: "Birthday" } });
    fireEvent.click(screen.getByRole("button", { name: "Confirm reservation" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit.mock.calls[0][0]).toEqual({ name: "Ana", email: "ana@example.com", phone: "", notes: "Birthday" });
  });
});

const row = (id: string, h: number, status: string, partySize = 2, tablesTaken = 2): BookRow => ({
  id,
  startsAt: at(29, h),
  partySize,
  customerName: `Guest ${id}`,
  customerEmail: `${id}@example.com`,
  customerPhone: null,
  notes: null,
  status,
  createdAt: at(28, 12),
  tablesTaken,
});

const rows = [row("a", 18, "confirmed", 4), row("b", 18, "pending"), row("c", 20, "cancelled", 6, 0)];
// Tuesday Sep 29 2026, 5 PM in the restaurant's time zone: before the first seating.
const now = Date.parse(at(29, 17));

describe("reservations view", () => {
  test("groups a day by seating time, with the tables the server counted", () => {
    expect(bySeating(rows).map((s) => [s.rows.length, s.tablesTaken])).toEqual([
      [2, 2],
      [1, 0],
    ]);
  });

  test("open days skip closed days", () => {
    const days = openDayKeys(siteConfig.reservations.hours, "America/Chicago", now, 3);
    expect(days).toHaveLength(3);
    for (const key of days) expect(siteConfig.reservations.hours[weekdayOf(key)]).not.toBeNull();
  });

  test("a closed day after a last seating at midnight is listed, so that seating shows", () => {
    // Wednesday's last seating is "24:00", which is 00:00 on Thursday. Thursday is closed.
    const hours = { ...siteConfig.reservations.hours, 3: { open: "17:00", close: "24:00" }, 4: null };
    const days = openDayKeys(hours, "America/Chicago", now, 7);
    expect(days).toContain("2026-10-01");
    expect(openDayKeys({ ...hours, 3: { open: "17:00", close: "23:30" } }, "America/Chicago", now, 7)).not.toContain("2026-10-01");
  });

  test("a day runs from the restaurant's midnight to the next one", () => {
    const range = dayRange("2026-09-29", "America/Chicago");
    expect(range.from).toBe("2026-09-29T05:00:00.000Z");
    expect(range.to).toBe("2026-09-30T05:00:00.000Z");
    // The day daylight saving time starts has 23 hours.
    const short = dayRange("2027-03-14", "America/Chicago");
    expect(Date.parse(short.to) - Date.parse(short.from)).toBe(23 * 3_600_000);
  });
});

describe("SeatingList", () => {
  test("offers Confirm only for a reservation to confirm", () => {
    const onConfirm = mock((_: ReservationRow) => {});
    render(
      <SeatingList
        rows={rows}
        tablesPerSlot={4}
        nowMs={now}
        busyIds={new Set()}
        onOpen={() => {}}
        onConfirm={onConfirm}
        onCancel={() => {}}
      />,
    );
    const confirm = screen.getAllByRole("button", { name: "Confirm" });
    expect(confirm).toHaveLength(1);
    fireEvent.click(confirm[0]);
    expect(onConfirm.mock.calls[0][0].id).toBe("b");
    expect(screen.getByText("2/4 tables")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
  });

  test("offers Show more while the server has more of the day", () => {
    const onShowMore = mock(() => {});
    // The server counts the tables, so a seating shows 3 taken with one row loaded.
    render(
      <SeatingList
        rows={[row("a", 18, "confirmed", 2, 3)]}
        tablesPerSlot={4}
        nowMs={now}
        busyIds={new Set()}
        hasMore
        onShowMore={onShowMore}
        onOpen={() => {}}
        onConfirm={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByText("3/4 tables")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Show more" }));
    expect(onShowMore).toHaveBeenCalledTimes(1);
  });

  test("disables the row menu's Confirm and Cancel while a request for the reservation runs", async () => {
    const onConfirm = mock((_: ReservationRow) => {});
    const onCancel = mock((_: ReservationRow) => {});
    render(
      <SeatingList
        rows={[rows[1]]}
        tablesPerSlot={4}
        nowMs={now}
        busyIds={new Set(["b"])}
        onOpen={() => {}}
        onConfirm={onConfirm}
        onCancel={onCancel}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Actions for Guest b" }));
    for (const name of ["Confirm", "Cancel reservation"]) {
      const item = await screen.findByRole("menuitem", { name });
      expect(item.getAttribute("aria-disabled")).toBe("true");
      fireEvent.click(item);
    }
    expect(onConfirm).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  test("shows an empty state for a day with no reservations", () => {
    render(
      <SeatingList
        rows={[]}
        tablesPerSlot={4}
        nowMs={now}
        busyIds={new Set()}
        onOpen={() => {}}
        onConfirm={() => {}}
        onCancel={() => {}}
      />,
    );
    expect(screen.getByText("No reservations this day")).toBeDefined();
  });
});

describe("CancelReservationDialog", () => {
  test("a request for one reservation does not lock or close the dialog for another", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    const view = render(<CancelReservationDialog reservation={rows[1]} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel reservation" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    // The list reloads first and the first reservation leaves it. The owner opens another.
    view.rerender(<CancelReservationDialog reservation={{ ...rows[0], status: "pending" }} onOpenChange={onOpenChange} onCancel={onCancel} />);
    expect(screen.getByRole("button", { name: "Cancel reservation" }).hasAttribute("disabled")).toBe(false);
    finish();
    await new Promise((r) => setTimeout(r, 20));
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  test("closes when the cancel succeeds and stays open when it fails", async () => {
    const onOpenChange = mock((_: boolean) => {});
    render(<CancelReservationDialog reservation={rows[1]} onOpenChange={onOpenChange} onCancel={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel reservation" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    cleanup();

    const stays = mock((_: boolean) => {});
    const failing = mock(async () => {
      throw new Error("no");
    });
    render(<CancelReservationDialog reservation={rows[1]} onOpenChange={stays} onCancel={failing} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel reservation" }));
    await waitFor(() => expect(failing).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole("button", { name: "Cancel reservation" })).toBeDefined());
    expect(stays).not.toHaveBeenCalled();
  });

  test("Escape does not close the dialog while the cancel runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<CancelReservationDialog reservation={rows[1]} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel reservation" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });
});

describe("ReservationSheet", () => {
  test("scrolls on a short screen and wraps a long note", () => {
    render(
      <ReservationSheet
        reservation={{ ...rows[1], notes: "A".repeat(400) }}
        changeable
        busy={false}
        onOpenChange={() => {}}
        onConfirm={() => {}}
        onCancel={() => {}}
      />,
    );
    // The kit's sheet is fixed at the full screen height; the content must scroll.
    expect(screen.getByRole("dialog").className).toContain("overflow-y-auto");
    expect(screen.getByText("A".repeat(400)).className).toContain("wrap-break-word");
  });
});
