import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SubscribeForm } from "../components/newsletter/subscribe-form";
import { SubscriberTable } from "../components/dashboard/subscriber-table";
import { subscribersCsv } from "../lib/format";
import type { SubscriberRow } from "../lib/stats";

afterEach(cleanup);

// Components take data as props and report through callbacks, so a test
// renders them from fixtures with no Pylon server.

function fillAndSend(email: string) {
  fireEvent.change(screen.getByLabelText("Email address"), { target: { value: email } });
  fireEvent.click(screen.getByRole("button", { name: "Subscribe" }));
}

describe("SubscribeForm", () => {
  const props = { ctaLabel: "Subscribe", placeholder: "you@example.com", successMessage: "You are in." };

  test("shows the success message after a subscribe", async () => {
    const onSubscribe = mock(async () => ({ alreadyJoined: false }));
    render(<SubscribeForm {...props} onSubscribe={onSubscribe} />);
    fillAndSend(" ada@example.com ");
    expect(await screen.findByText("You are in.")).toBeDefined();
    expect(onSubscribe).toHaveBeenCalledWith("ada@example.com");
  });

  test("says so when the email is on the list already", async () => {
    render(<SubscribeForm {...props} onSubscribe={async () => ({ alreadyJoined: true })} />);
    fillAndSend("ada@example.com");
    expect(await screen.findByText("You are already on the list.")).toBeDefined();
  });

  test("shows the error and keeps the form", async () => {
    render(
      <SubscribeForm
        {...props}
        onSubscribe={async () => {
          throw new Error("Enter a valid email address.");
        }}
      />,
    );
    fillAndSend("nope@nope");
    expect(await screen.findByText("Enter a valid email address.")).toBeDefined();
    expect(screen.getByRole("button", { name: "Subscribe" })).toBeDefined();
  });
});

describe("SubscriberTable", () => {
  const rows: SubscriberRow[] = Array.from({ length: 60 }, (_, i) => ({
    id: `s${i}`,
    email: i === 0 ? "newest@example.com" : `reader${i}@example.com`,
    createdAt: new Date(Date.UTC(2026, 0, 60 - i)).toISOString(),
  }));

  test("shows 50 rows, then the next page", () => {
    render(<SubscriberTable subscribers={rows} onExport={() => {}} />);
    expect(screen.getAllByRole("row").length).toBe(51);
    fireEvent.click(screen.getByRole("button", { name: "Show 10 more" }));
    expect(screen.getAllByRole("row").length).toBe(61);
  });

  test("the search filters by email", () => {
    render(<SubscriberTable subscribers={rows} onExport={() => {}} />);
    fireEvent.change(screen.getByLabelText("Search subscribers"), { target: { value: "newest" } });
    expect(screen.getAllByRole("row").length).toBe(2);
    expect(screen.getByText("newest@example.com")).toBeDefined();
  });

  test("an empty list has an empty state and no export", () => {
    render(<SubscriberTable subscribers={[]} onExport={() => {}} />);
    expect(screen.getByText("No subscribers yet")).toBeDefined();
    expect((screen.getByRole("button", { name: "Export CSV" }) as HTMLButtonElement).disabled).toBe(true);
  });
});

test("subscribersCsv quotes a cell with a comma", () => {
  expect(subscribersCsv([{ email: 'a,"b"@x.com', createdAt: "t" }])).toBe(
    'email,subscribed_at\n"a,""b""@x.com",t',
  );
});
