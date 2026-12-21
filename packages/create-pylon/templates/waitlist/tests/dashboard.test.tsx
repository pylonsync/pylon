import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { SignupTable } from "../components/dashboard/signup-table";
import { StatCards } from "../components/dashboard/stat-cards";
import { signupsCsv } from "../lib/format";
import type { SignupRow } from "../lib/stats";

afterEach(cleanup);

// The dashboard components take data as props, so these tests need no mocks.
// `app/dashboard/dashboard-client.tsx` owns the Pylon calls.

const signups: SignupRow[] = [
  { id: "s3", email: "cara@example.com", createdAt: "2026-03-03T10:00:00Z" },
  { id: "s2", email: "ben@example.com", createdAt: "2026-03-02T10:00:00Z" },
  { id: "s1", email: "ana@example.com", createdAt: "2026-03-01T10:00:00Z" },
];

test("the stat cards show each total", () => {
  render(<StatCards total={1234} last7={56} today={7} />);
  expect(screen.getByText("1,234")).toBeDefined();
  expect(screen.getByText("56")).toBeDefined();
  expect(screen.getByText("7")).toBeDefined();
});

test("rows are numbered in join order, newest first", () => {
  render(<SignupTable signups={signups} onExport={() => {}} />);
  const rows = within(screen.getByRole("table", { name: "Signups" })).getAllByRole("row").slice(1);
  expect(rows.map((row) => row.textContent?.slice(0, 1))).toEqual(["3", "2", "1"]);
});

test("search filters by email and can be cleared", () => {
  render(<SignupTable signups={signups} onExport={() => {}} />);
  const search = screen.getByLabelText("Search signups");
  fireEvent.change(search, { target: { value: "BEN" } });
  expect(screen.getByText("ben@example.com")).toBeDefined();
  expect(screen.queryByText("ana@example.com")).toBeNull();
  fireEvent.change(search, { target: { value: "nobody" } });
  fireEvent.click(screen.getByRole("button", { name: "Clear search" }));
  expect(screen.getByText("ana@example.com")).toBeDefined();
});

test("export is off with no signups", () => {
  render(<SignupTable signups={[]} onExport={() => {}} />);
  expect(screen.getByText("No signups")).toBeDefined();
  expect((screen.getByRole("button", { name: "Export CSV" }) as HTMLButtonElement).disabled).toBe(true);
});

test("the CSV quotes a value with a comma or a quote", () => {
  const csv = signupsCsv([{ id: "x", email: 'a,"b"@example.com', createdAt: "2026-03-01" }]);
  expect(csv).toBe('email,joined_at\n"a,""b""@example.com",2026-03-01');
});
