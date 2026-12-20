import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { RequestRow } from "../lib/requests";

// The requests page against plain data. The calls it makes go to `calls`;
// the search params open the sheet of request r1.
const calls: Array<{ name: string; args: Record<string, unknown> }> = [];
const real = await import("@pylonsync/react");
mock.module("@pylonsync/react", () => ({
  ...real,
  callFn: async (name: string, args: Record<string, unknown>) => {
    calls.push({ name, args });
    return {};
  },
  useRouter: () => ({ push() {}, replace() {}, back() {} }),
  useSearchParams: () => new URLSearchParams("request=r1"),
}));

const { Requests } = await import("../app/requests-view");

afterEach(() => {
  cleanup();
  calls.length = 0;
});

function request(over: Partial<RequestRow> = {}): RequestRow {
  return {
    id: "r1",
    title: "Monitor",
    details: "27 inch",
    amountCents: 32900,
    category: "hardware",
    status: "pending",
    requesterId: "me",
    requesterName: "Sam Lee",
    createdAt: "2026-12-01T10:00:00.000Z",
    updatedAt: "2026-12-01T10:00:00.000Z",
    ...over,
  } as RequestRow;
}

function data(row: RequestRow, isAdmin: boolean) {
  return {
    me: { userId: "me" },
    isAdmin,
    requests: [row],
    activities: [],
    loading: false,
  } as never;
}

test("an edit sends only the fields changed in the form, not a field that synced in meanwhile", async () => {
  const view = render(<Requests data={data(request(), false)} />);
  fireEvent.click(screen.getByRole("button", { name: "Edit" }));
  // Another tab changes the amount while the form is open.
  view.rerender(<Requests data={data(request({ amountCents: 99900, updatedAt: "2026-12-01T11:00:00.000Z" }), false)} />);
  const title = screen.getByLabelText("Title") as HTMLInputElement;
  fireEvent.change(title, { target: { value: "Two monitors" } });
  await act(async () => {
    fireEvent.submit(title.form!);
  });
  expect(calls).toEqual([{ name: "editRequest", args: { requestId: "r1", title: "Two monitors" } }]);
});

test("an approval names the revision on screen", async () => {
  render(<Requests data={data(request({ requesterId: "someone" }), true)} />);
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
  });
  expect(calls).toEqual([
    {
      name: "decideRequest",
      args: { requestId: "r1", decision: "approved", seenUpdatedAt: "2026-12-01T10:00:00.000Z" },
    },
  ]);
});
