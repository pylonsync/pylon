import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ContactForm } from "../components/contact-form";
import { InquiryList } from "../components/studio/inquiry-list";
import { LineItemsEditor } from "../components/studio/line-items-editor";
import { SlotsLine } from "../components/slots-line";
import type { InquiryRow } from "../lib/agency";
import { ConfirmDialog } from "../components/studio/confirm-dialog";

afterEach(cleanup);

// Components take data as props and report through callbacks, so a test
// renders them from fixtures with no Pylon server.

const inquiry = (id: string, status: string): InquiryRow => ({
  id,
  name: `Lead ${id}`,
  email: `${id}@example.com`,
  status,
  createdAt: "2026-01-01",
});

describe("ContactForm", () => {
  const props = { projectTypes: ["Website"], budgets: ["$10k"], confirmation: "We will write soon." };

  test("asks for the name and email before it sends", () => {
    const onSubmit = mock(async () => {});
    render(<ContactForm {...props} onSubmit={onSubmit} />);
    fireEvent.click(screen.getByRole("button", { name: "Send inquiry" }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getByText("Enter your name and your email.")).toBeTruthy();
  });

  test("sends the trimmed draft and shows the confirmation", async () => {
    const onSubmit = mock(async () => {});
    render(<ContactForm {...props} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: " Ada " } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ada@example.com" } });
    fireEvent.click(screen.getByRole("button", { name: "Send inquiry" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith({ name: "Ada", email: "ada@example.com" }));
    expect((await screen.findByRole("status")).textContent).toContain("We will write soon.");
  });

  test("says when every slot is taken", () => {
    render(<ContactForm {...props} bookedOut={{ period: "Q1 2027" }} onSubmit={async () => {}} />);
    expect(screen.getByText(/fully booked through Q1 2027/)).toBeTruthy();
  });
});

describe("SlotsLine", () => {
  test("shows the count and the window, or booked out", () => {
    const { rerender } = render(<SlotsLine openSlots={1} period="Q4 2026" />);
    expect(screen.getByTestId("slots-line").textContent).toBe("1 project slot open, Q4 2026");
    rerender(<SlotsLine openSlots={0} period="Q4 2026" />);
    expect(screen.getByTestId("slots-line").textContent).toBe("Booked through Q4 2026");
  });
});

describe("InquiryList", () => {
  test("Book shows for a lead that is not booked", () => {
    const onBook = mock(() => {});
    render(
      <InquiryList
        inquiries={[inquiry("a", "new"), inquiry("b", "booked")]}
        busyId={null}
        onBook={onBook}
        onDecline={() => {}}
      />,
    );
    const book = screen.getAllByRole("button", { name: "Book" });
    expect(book).toHaveLength(1);
    fireEvent.click(book[0]);
    expect(onBook).toHaveBeenCalledWith(expect.objectContaining({ id: "a" }));
    expect(screen.getByText("New lead")).toBeTruthy();
    expect(screen.getByText("Booked")).toBeTruthy();
  });
});

describe("LineItemsEditor", () => {
  test("adds a line and totals the lines", () => {
    const onChange = mock(() => {});
    render(
      <LineItemsEditor
        items={[
          { description: "Design", quantity: "2", unit: "100" },
          { description: "Build", quantity: "1", unit: "50.5" },
        ]}
        onChange={onChange}
      />,
    );
    expect(screen.getByText("$250.50")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Add a line" }));
    expect(onChange).toHaveBeenCalledWith(expect.arrayContaining([{ description: "", quantity: "1", unit: "" }]));
  });
});

describe("ConfirmDialog", () => {
  const props = { open: true, title: "Delete this?", description: "You cannot undo this." };

  test("closes after the action finishes", async () => {
    const onOpenChange = mock(() => {});
    render(<ConfirmDialog {...props} onOpenChange={onOpenChange} onConfirm={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  test("stays open when the action throws", async () => {
    const onOpenChange = mock(() => {});
    const onConfirm = mock(async () => {
      throw new Error("No.");
    });
    render(<ConfirmDialog {...props} onOpenChange={onOpenChange} onConfirm={onConfirm} />);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onConfirm).toHaveBeenCalled());
    await waitFor(() => expect((screen.getByRole("button", { name: "Delete" }) as HTMLButtonElement).disabled).toBe(false));
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });
});
