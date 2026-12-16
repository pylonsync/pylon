import { afterEach, expect, mock, test } from "bun:test";
import type { ReactNode } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

// The live count reads the WaitlistStat row. Mock the data boundary so the test
// controls what the "server" says.
let statRows: { id: string; count: number; updatedAt: string }[] = [];
let loading = false;
const calls: string[] = [];
mock.module("@pylonsync/react", () => ({
  db: { useQuery: () => ({ data: statRows, loading }) },
  callFn: async (name: string) => {
    calls.push(name);
    return name === "joinWaitlist" ? { ok: true, alreadyJoined: false } : { seeded: false };
  },
}));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: ReactNode }) => <>{children}</>,
}));
const { LiveCount, SignupForm } = await import("../app/(marketing)/waitlist-hero");
const { siteConfig } = await import("../lib/site.config");

afterEach(() => {
  cleanup();
  statRows = [];
  loading = false;
  calls.length = 0;
});

test("shows the table's count, with no vanity baseline", () => {
  statRows = [{ id: "w", count: 42, updatedAt: "" }];
  render(<LiveCount importedCount={0} label="people on the list" labelOne="person on the list" />);
  expect(screen.getByTestId("live-count").textContent).toBe("42");
});

test("shows nothing, not a placeholder number, before the first sync", () => {
  loading = true;
  render(<LiveCount importedCount={0} label="people on the list" labelOne="person on the list" />);
  expect(screen.queryByTestId("live-count")).toBeNull();
});

test("uses the singular label for one signup", () => {
  statRows = [{ id: "w", count: 1, updatedAt: "" }];
  const { container } = render(
    <LiveCount importedCount={0} label="people on the list" labelOne="person on the list" />,
  );
  expect(container.textContent).toContain("1person on the list");
});

test("shows nothing while the list is empty", () => {
  statRows = [{ id: "w", count: 0, updatedAt: "" }];
  render(<LiveCount importedCount={0} label="people on the list" labelOne="person on the list" />);
  expect(screen.queryByTestId("live-count")).toBeNull();
});

async function submitEmail(value: string) {
  render(<SignupForm hero={siteConfig.hero} showCountNote={false} />);
  fireEvent.change(screen.getByLabelText("Email address"), { target: { value } });
  await act(async () => {
    fireEvent.submit(screen.getByLabelText("Email address").closest("form")!);
  });
}

test("an empty email shows an error and sends nothing", async () => {
  await submitEmail("   ");
  expect(screen.getByText("Enter a valid email address.")).toBeDefined();
  expect(calls.filter((c) => c === "joinWaitlist")).toEqual([]);
});

test("an address the server's sign-up check refuses is refused before the request", async () => {
  await submitEmail("a@b..com");
  expect(screen.getByText("Enter a valid email address.")).toBeDefined();
  expect(calls.filter((c) => c === "joinWaitlist")).toEqual([]);
});

test("a valid email joins the list", async () => {
  await submitEmail("Ana@Example.com");
  expect(calls.filter((c) => c === "joinWaitlist")).toEqual(["joinWaitlist"]);
});
