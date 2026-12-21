import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SlotGrid } from "../components/booking/slot-grid";
import { BookingForm } from "../components/booking/booking-form";
import { BookingList } from "../components/dashboard/booking-list";
import { BookingTabs } from "../components/dashboard/booking-tabs";
import { CancelBookingDialog } from "../components/dashboard/cancel-booking-dialog";
import { BookingSheet } from "../components/dashboard/booking-sheet";
import { FaqList } from "../components/faq-list";
import { renderToString } from "react-dom/server";
import { groupByDay, isChangeable } from "../lib/bookings-view";
import { siteConfig } from "../lib/site.config";
import type { BookingRow } from "../lib/booking";
import type { Slot } from "../lib/slots";
import { zonedInstant } from "../lib/zoned-time";

afterEach(cleanup);

// The components take data as props and report changes through callbacks,
// because the page containers own `db` and `callFn`. No mocking is needed.

// A time on Tuesday 2026-09-29 in the shop's time zone, so the tests do not
// depend on the zone of the machine that runs them.
const at = (h: number, m = 0) =>
  new Date(zonedInstant("2026-09-29", h * 60 + m, siteConfig.booking.timeZone)!).toISOString();
const slot = (h: number, m: number, state: Slot["state"]): Slot => ({
  startsAt: at(h, m),
  endsAt: at(h, m + 30),
  available: state === "open",
  state,
});

describe("SlotGrid", () => {
  const slots = [slot(9, 0, "past"), slot(9, 30, "taken"), slot(10, 0, "open"), slot(10, 30, "open")];

  test("leaves out past times and disables booked ones", () => {
    render(<SlotGrid slots={slots} selected={null} onSelect={() => {}} />);
    const group = screen.getByRole("group", { name: "Time" });
    const buttons = within(group).getAllByRole("button");
    expect(buttons).toHaveLength(3);
    expect(buttons[0].getAttribute("aria-label")).toContain("booked");
    expect(buttons[0].hasAttribute("disabled") || buttons[0].getAttribute("aria-disabled") === "true").toBe(true);
    expect(screen.getByText(/2 open/)).toBeDefined();
  });

  test("reports the time a visitor picks", () => {
    const onSelect = mock((_: Slot) => {});
    render(<SlotGrid slots={slots} selected={null} onSelect={onSelect} />);
    const group = screen.getByRole("group", { name: "Time" });
    fireEvent.click(within(group).getAllByRole("button")[1]);
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0][0].startsAt).toBe(at(10, 0));
  });

  test("says when the day is closed", () => {
    render(<SlotGrid slots={[]} selected={null} onSelect={() => {}} />);
    expect(screen.getByText(/Closed that day/)).toBeDefined();
  });
});

describe("BookingForm", () => {
  test("asks for a name and an email before it submits", async () => {
    const onSubmit = mock(async () => null);
    render(<BookingForm serviceName="Haircut" startsAt={at(10)} onChange={() => {}} onSubmit={onSubmit} />);
    fireEvent.submit(screen.getByRole("button", { name: "Confirm booking" }).closest("form")!);
    expect(await screen.findByText("Enter your name and email.")).toBeDefined();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  test("shows the error the server sends back", async () => {
    const onSubmit = mock(async () => "Someone booked that time first. Pick another time.");
    render(<BookingForm serviceName="Haircut" startsAt={at(10)} onChange={() => {}} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ana" } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ana@example.com" } });
    fireEvent.click(screen.getByRole("button", { name: "Confirm booking" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(await screen.findByText(/Someone booked that time first/)).toBeDefined();
  });
});

const booking = (id: string, h: number, status: string): BookingRow => ({
  id,
  serviceSlug: "haircut",
  startsAt: at(h),
  endsAt: at(h, 45),
  customerName: `Customer ${id}`,
  customerEmail: `${id}@example.com`,
  customerPhone: null,
  status,
  createdAt: at(8),
});

const rows = [booking("a", 9, "confirmed"), booking("b", 11, "pending"), booking("c", 13, "cancelled")];
describe("BookingList", () => {
  test("offers Confirm only for a booking to confirm", () => {
    const onConfirm = mock((_: BookingRow) => {});
    render(
      <BookingList
        bookings={rows.slice(0, 2)}
        services={siteConfig.services.items}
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
  });

  test("disables the row menu's Confirm and Cancel while a request for the booking runs", async () => {
    const onConfirm = mock((_: BookingRow) => {});
    const onCancel = mock((_: BookingRow) => {});
    render(
      <BookingList
        bookings={rows.slice(1, 2)}
        services={siteConfig.services.items}
        busyIds={new Set(["b"])}
        onOpen={() => {}}
        onConfirm={onConfirm}
        onCancel={onCancel}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Actions for Customer b" }));
    for (const name of ["Confirm", "Cancel booking"]) {
      const item = await screen.findByRole("menuitem", { name });
      expect(item.getAttribute("aria-disabled")).toBe("true");
      fireEvent.click(item);
    }
    expect(onConfirm).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  test("opens a booking from the customer's name", () => {
    const onOpen = mock((_: BookingRow) => {});
    render(
      <BookingList
        bookings={rows.slice(0, 1)}
        services={siteConfig.services.items}
        busyIds={new Set()}
        onOpen={onOpen}
        onConfirm={() => {}}
        onCancel={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Customer a" }));
    expect(onOpen).toHaveBeenCalledTimes(1);
  });
});

describe("FaqList", () => {
  test("puts every answer in the server HTML", () => {
    const html = renderToString(
      <FaqList
        items={[
          { q: "Do you take walk-ins?", a: "Yes, when a chair is free." },
          { q: "Can I pay by card?", a: "Yes, every card." },
        ]}
      />,
    );
    expect(html).toContain("Yes, when a chair is free.");
    expect(html).toContain("Yes, every card.");
  });
});

describe("BookingSheet", () => {
  test("scrolls on a short screen", () => {
    render(
      <BookingSheet
        booking={booking("s", 9, "pending")}
        service={siteConfig.services.items[0]}
        busy={false}
        onOpenChange={() => {}}
        onConfirm={() => {}}
        onCancel={() => {}}
      />,
    );
    // The kit's sheet is fixed at the full screen height; the content must scroll.
    expect(screen.getByRole("dialog").className).toContain("overflow-y-auto");
  });
});

describe("groupByDay", () => {
  test("groups by the shop's day, not the UTC day", () => {
    // 11 PM Tuesday in Chicago is Wednesday in UTC.
    const late = { ...booking("z", 10, "confirmed"), startsAt: "2026-09-30T04:00:00.000Z" };
    const groups = groupByDay([late], "America/Chicago", Date.parse("2026-09-01T18:00:00.000Z"));
    expect(groups.map((g) => [g.key, g.day])).toEqual([["2026-09-29", "Tuesday, Sep 29"]]);
  });

  test("keeps the same date of two years apart and names the year", () => {
    // 10 AM in Chicago.
    const old = { ...booking("x", 10, "confirmed"), startsAt: "2020-12-16T16:00:00.000Z" };
    const now = { ...booking("y", 10, "confirmed"), startsAt: "2026-12-16T16:00:00.000Z" };
    const groups = groupByDay([now, old], "America/Chicago", Date.parse("2026-12-01T18:00:00.000Z"));
    expect(groups.map((g) => g.bookings.map((b) => b.id))).toEqual([["y"], ["x"]]);
    expect(groups[0].day).toBe("Wednesday, Dec 16");
    expect(groups[1].day).toBe("Wednesday, Dec 16, 2020");
  });
});

describe("BookingTabs", () => {
  const counts = { upcoming: 120, pending: 0, past: 1, cancelled: 1 };
  const props = {
    onTabChange: () => {},
    counts,
    hasMore: false,
    loadingMore: false,
    onShowMore: () => {},
    services: siteConfig.services.items,
    busyIds: new Set<string>(),
    onOpen: () => {},
    onConfirm: () => {},
    onCancel: () => {},
  };

  test("shows each tab's count from the server and an empty state", () => {
    render(<BookingTabs {...props} tab="pending" rows={[]} />);
    expect(screen.getByRole("tab", { name: /Upcoming\s*120/ })).toBeDefined();
    expect(screen.getByText("Nothing to confirm")).toBeDefined();
  });

  test("offers Show more while the server has more rows", () => {
    const onShowMore = mock(() => {});
    render(<BookingTabs {...props} tab="upcoming" rows={rows.slice(0, 2)} hasMore onShowMore={onShowMore} />);
    fireEvent.click(screen.getByRole("button", { name: "Show more" }));
    expect(onShowMore).toHaveBeenCalledTimes(1);
    // The last day can continue on the next page, so its count is left out.
    expect(screen.queryByText(/\d+ bookings?$/)).toBeNull();
    cleanup();

    render(<BookingTabs {...props} tab="upcoming" rows={rows.slice(0, 2)} />);
    expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
    expect(screen.getByText("2 bookings")).toBeDefined();
  });
});

describe("CancelBookingDialog", () => {
  test("a request for one booking does not lock or close the dialog for another", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    const view = render(<CancelBookingDialog booking={booking("p", 9, "pending")} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel booking" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    // The list reloads first and the first booking leaves it. The owner opens another.
    view.rerender(<CancelBookingDialog booking={booking("q", 11, "pending")} onOpenChange={onOpenChange} onCancel={onCancel} />);
    expect(screen.getByRole("button", { name: "Cancel booking" }).hasAttribute("disabled")).toBe(false);
    finish();
    await new Promise((r) => setTimeout(r, 20));
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  test("closes when the cancel succeeds and stays open when it fails", async () => {
    const target = booking("p", 9, "pending");
    const onOpenChange = mock((_: boolean) => {});
    render(<CancelBookingDialog booking={target} onOpenChange={onOpenChange} onCancel={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel booking" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    cleanup();

    const stays = mock((_: boolean) => {});
    const failing = mock(async () => {
      throw new Error("no");
    });
    render(<CancelBookingDialog booking={target} onOpenChange={stays} onCancel={failing} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel booking" }));
    await waitFor(() => expect(failing).toHaveBeenCalledTimes(1));
    expect(stays).not.toHaveBeenCalled();
  });

  test("Escape does not close the dialog while the cancel runs", async () => {
    const onOpenChange = mock((_: boolean) => {});
    let finish: () => void = () => {};
    const onCancel = mock(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<CancelBookingDialog booking={booking("p", 9, "pending")} onOpenChange={onOpenChange} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel booking" }));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onOpenChange).not.toHaveBeenCalled();
    finish();
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("a cancelled booking can no longer change", () => {
    expect(isChangeable(booking("a", 9, "pending"))).toBe(true);
    expect(isChangeable(booking("b", 9, "cancelled"))).toBe(false);
  });
});
