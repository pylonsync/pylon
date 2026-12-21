import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ListingItem } from "../components/directory/listing-item";
import { ListingList } from "../components/directory/listing-list";
import { SubmitForm } from "../components/submit-form";
import { QueueTabs } from "../components/dashboard/queue-tabs";
import { SubmissionSheet } from "../components/dashboard/submission-sheet";
import type { ListingRow, SubmissionRow } from "../lib/directory";

afterEach(cleanup);

// Components take data as props and report through callbacks, so a test
// renders them from fixtures with no Pylon server.

const listing: ListingRow = {
  id: "l1",
  name: "Tidepool DB",
  tagline: "Postgres with a realtime sync engine.",
  url: "https://example.com/tidepool",
  category: "Database",
  tags: "postgres, realtime",
  votes: 342,
  featured: true,
  createdAt: "2026-01-01T00:00:00Z",
};

const submission = (id: string, status: string, name = `Tool ${id}`): SubmissionRow => ({
  id,
  submitterName: "Ada",
  submitterEmail: "ada@example.com",
  name,
  tagline: "Does one thing.",
  url: `https://example.com/${id}`,
  category: "AI",
  status,
  createdAt: new Date().toISOString(),
});

describe("ListingItem", () => {
  test("shows the listing and votes once", () => {
    const onVote = mock(() => {});
    render(
      <ul>
        <ListingItem listing={listing} voted={false} onVote={onVote} />
      </ul>,
    );
    expect(screen.getByText("Tidepool DB")).toBeDefined();
    expect(screen.getByText("Featured")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Upvote, 342 votes" }));
    expect(onVote).toHaveBeenCalledTimes(1);
  });

  test("a cast vote is pressed and disabled", () => {
    render(
      <ul>
        <ListingItem listing={listing} voted onVote={() => {}} />
      </ul>,
    );
    const button = screen.getByRole("button", { name: "Upvoted, 342 votes" });
    expect(button.getAttribute("aria-pressed")).toBe("true");
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("ListingList", () => {
  test("a filtered search with no hits offers to clear the filters", () => {
    const onClear = mock(() => {});
    render(
      <ListingList
        listings={[]}
        loading={false}
        filtered
        isVoted={() => false}
        onVote={() => {}}
        onClearFilters={onClear}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    expect(onClear).toHaveBeenCalledTimes(1);
  });
});

describe("SubmitForm", () => {
  test("asks for the required fields before it submits", async () => {
    const onSubmit = mock(async () => {});
    render(<SubmitForm categories={["AI", "Database"]} onSubmit={onSubmit} />);
    fireEvent.click(screen.getByRole("button", { name: "Send for review" }));
    expect(await screen.findByText(/Enter your name, your email/)).toBeDefined();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  test("sends the trimmed draft with the first category", async () => {
    const onSubmit = mock(async () => {});
    render(<SubmitForm categories={["AI", "Database"]} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Your name"), { target: { value: " Ada " } });
    fireEvent.change(screen.getByLabelText("Your email"), { target: { value: "ada@example.com" } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Relaygate" } });
    fireEvent.change(screen.getByLabelText("URL"), { target: { value: "https://example.com" } });
    fireEvent.click(screen.getByRole("button", { name: "Send for review" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit.mock.calls[0]).toEqual([
      expect.objectContaining({ submitterName: "Ada", name: "Relaygate", category: "AI" }),
    ]);
  });

  test("shows the error a failed submit throws", async () => {
    render(
      <SubmitForm
        categories={["AI"]}
        onSubmit={async () => {
          throw new Error("Enter a valid email address.");
        }}
      />,
    );
    fireEvent.change(screen.getByLabelText("Your name"), { target: { value: "Ada" } });
    fireEvent.change(screen.getByLabelText("Your email"), { target: { value: "nope" } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Relaygate" } });
    fireEvent.change(screen.getByLabelText("URL"), { target: { value: "https://example.com" } });
    fireEvent.click(screen.getByRole("button", { name: "Send for review" }));
    expect(await screen.findByText("Enter a valid email address.")).toBeDefined();
  });
});

describe("QueueTabs", () => {
  const rows = [submission("a", "new"), submission("b", "new"), submission("c", "approved")];

  test("each tab shows its count", () => {
    render(
      <QueueTabs
        submissions={rows}
        value="new"
        busyIds={new Set()}
        onValueChange={() => {}}
        onOpen={() => {}}
        onApprove={() => {}}
        onReject={() => {}}
      />,
    );
    expect(screen.getByRole("tab", { name: /Pending\s*2/ })).toBeDefined();
    expect(screen.getByRole("tab", { name: /Approved\s*1/ })).toBeDefined();
    expect(screen.getByRole("tab", { name: /Rejected\s*0/ })).toBeDefined();
  });

  test("Approve on a pending row reports that row", () => {
    const onApprove = mock((_s: SubmissionRow) => {});
    render(
      <QueueTabs
        submissions={rows}
        value="new"
        busyIds={new Set()}
        onValueChange={() => {}}
        onOpen={() => {}}
        onApprove={onApprove}
        onReject={() => {}}
      />,
    );
    fireEvent.click(screen.getAllByRole("button", { name: "Approve" })[0]);
    expect(onApprove.mock.calls[0][0].id).toBe("a");
  });
});

describe("SubmissionSheet", () => {
  test("shows the submitter and the actions for a pending submission", () => {
    const onReject = mock((_s: SubmissionRow) => {});
    render(
      <SubmissionSheet
        submission={submission("a", "new", "Relaygate")}
        busy={false}
        onOpenChange={() => {}}
        onApprove={() => {}}
        onReject={onReject}
      />,
    );
    expect(screen.getByText("Relaygate")).toBeDefined();
    expect(screen.getByText("ada@example.com")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Reject" }));
    expect(onReject).toHaveBeenCalledTimes(1);
  });
});
