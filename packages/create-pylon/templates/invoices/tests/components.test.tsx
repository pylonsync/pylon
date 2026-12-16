import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { LineItems } from "../components/line-items";
import { LineItemForm } from "../components/line-item-form";
import { InvoiceForm } from "../components/invoice-form";
import { TotalsPanel } from "../components/totals-panel";
import { PaymentDialog } from "../components/payment-dialog";
import { StatusBadge } from "../components/status-badge";
import { totals, type LineItem } from "../lib/billing";

afterEach(cleanup);

// Tier 2: components. No mocking needed — they take data as props and report
// changes through callbacks, because the container owns `db`.

const items: LineItem[] = [
  {
    id: "l1",
    invoiceId: "i1",
    description: "Senior engineering",
    quantityMilli: 32_000,
    unitPriceCents: 16_500,
  },
];

const noop = () => {};

describe("LineItems", () => {
  test("renders the line with its computed amount", () => {
    render(<LineItems items={items} editable onAdd={noop} onUpdate={noop} onRemove={noop} />);
    expect(screen.getByText("Senior engineering")).toBeDefined();
    expect(screen.getByText("32")).toBeDefined();
    expect(screen.getByText("$5,280.00")).toBeDefined();
  });

  test("a draft offers Add line and a menu on each line", () => {
    render(<LineItems items={items} editable onAdd={noop} onUpdate={noop} onRemove={noop} />);
    expect(screen.getByRole("button", { name: /add line/i })).toBeDefined();
    expect(screen.getByRole("button", { name: "Actions for Senior engineering" })).toBeDefined();
  });

  test("a sent invoice hides the editing controls", () => {
    // It's a document someone is paying against; editing desyncs it from their copy.
    render(<LineItems items={items} editable={false} onAdd={noop} onUpdate={noop} onRemove={noop} />);
    expect(screen.queryByRole("button", { name: /add line/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /actions for/i })).toBeNull();
  });

  test("no lines shows a placeholder row, not an empty table", () => {
    render(<LineItems items={[]} editable onAdd={noop} onUpdate={noop} onRemove={noop} />);
    expect(screen.getByText(/has no lines/)).toBeDefined();
  });
});

describe("LineItemForm", () => {
  test("parses the typed quantity and price into integers", async () => {
    const added: unknown[] = [];
    render(<LineItemForm submitLabel="Add line" onSubmit={(d) => void added.push(d)} onCancel={noop} />);
    fireEvent.change(screen.getByLabelText("Description"), { target: { value: "Training" } });
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "1.5" } });
    fireEvent.change(screen.getByLabelText("Unit price"), { target: { value: "450.50" } });
    expect(screen.getByText("Amount $675.75")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Add line" }));
    await waitFor(() =>
      expect(added).toEqual([{ description: "Training", quantityMilli: 1500, unitPriceCents: 45_050 }]),
    );
  });

  test("an unreadable price can't be added", () => {
    // Silently billing $0.00 for a typo is the failure this prevents.
    const added: unknown[] = [];
    render(<LineItemForm submitLabel="Add line" onSubmit={(d) => void added.push(d)} onCancel={noop} />);
    fireEvent.change(screen.getByLabelText("Description"), { target: { value: "X" } });
    fireEvent.change(screen.getByLabelText("Unit price"), { target: { value: "abc" } });
    expect((screen.getByRole("button", { name: "Add line" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Add line" }));
    expect(added).toEqual([]);
    expect(screen.getByText(/enter an amount/i)).toBeDefined();
  });

  test("editing starts from the line", () => {
    render(
      <LineItemForm
        initial={{ description: "Training", quantityMilli: 1500, unitPriceCents: 45_050 }}
        submitLabel="Save line"
        onSubmit={noop}
        onCancel={noop}
      />,
    );
    expect((screen.getByLabelText("Quantity") as HTMLInputElement).value).toBe("1.5");
    expect((screen.getByLabelText("Unit price") as HTMLInputElement).value).toBe("450.50");
  });
});

describe("InvoiceForm", () => {
  test("sends the terms and the tax rate in basis points", async () => {
    const drafts: unknown[] = [];
    render(<InvoiceForm clients={[]} onSubmit={(d) => void drafts.push(d)} onCancel={noop} />);
    fireEvent.change(screen.getByLabelText("Tax rate"), { target: { value: "8.75" } });
    fireEvent.click(screen.getByRole("button", { name: "Create draft" }));
    await waitFor(() => expect(drafts).toEqual([{ clientId: "", dueInDays: 30, taxRateBps: 875 }]));
  });

  test("refuses a tax rate above 100", () => {
    render(<InvoiceForm clients={[]} onSubmit={noop} onCancel={noop} />);
    fireEvent.change(screen.getByLabelText("Tax rate"), { target: { value: "120" } });
    expect((screen.getByRole("button", { name: "Create draft" }) as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("TotalsPanel", () => {
  test("shows subtotal, tax, total and balance in reading order", () => {
    const t = totals(
      { id: "i1", number: "INV-1", status: "sent", taxRateBps: 875 },
      items,
      [{ id: "p", invoiceId: "i1", amountCents: 100_000 }],
    );
    const { container } = render(<TotalsPanel totals={t} taxRateBps={875} />);
    const text = container.textContent ?? "";
    expect(text).toContain("$5,280.00");
    expect(text).toContain("Tax (8.75%)");
    expect(text).toContain("Balance due");
  });

  test("hides the tax row when there's no tax", () => {
    const t = totals({ id: "i1", number: "INV-1", status: "sent" }, items, []);
    const { container } = render(<TotalsPanel totals={t} taxRateBps={0} />);
    expect(container.textContent).not.toContain("Tax");
  });
});

describe("PaymentDialog", () => {
  test("defaults to the outstanding balance", () => {
    // Retyping the figure is how a typo gets in.
    render(
      <PaymentDialog open balanceCents={52_800} onOpenChange={() => {}} onRecord={() => {}} />,
    );
    expect((screen.getByLabelText("Amount") as HTMLInputElement).value).toBe("528.00");
  });

  test("records the parsed amount in cents", async () => {
    const recorded: unknown[] = [];
    render(
      <PaymentDialog
        open
        balanceCents={52_800}
        onOpenChange={() => {}}
        onRecord={(cents, method) => recorded.push([cents, method])}
      />,
    );
    fireEvent.change(screen.getByLabelText("Amount"), { target: { value: "250.25" } });
    fireEvent.click(screen.getByRole("button", { name: /record payment/i }));
    await waitFor(() => expect(recorded).toEqual([[25_025, "bank"]]));
  });

  test("refuses more than the balance", () => {
    const recorded: unknown[] = [];
    render(
      <PaymentDialog
        open
        balanceCents={1000}
        onOpenChange={() => {}}
        onRecord={(cents) => recorded.push(cents)}
      />,
    );
    fireEvent.change(screen.getByLabelText("Amount"), { target: { value: "50" } });
    fireEvent.click(screen.getByRole("button", { name: /record payment/i }));
    expect(recorded).toEqual([]);
    expect(screen.getByText(/more than the balance/i)).toBeDefined();
  });

  test("renders nothing when closed", () => {
    const { container } = render(
      <PaymentDialog
        open={false}
        balanceCents={1000}
        onOpenChange={() => {}}
        onRecord={() => {}}
      />,
    );
    expect(container.firstChild).toBeNull();
  });
});

describe("StatusBadge", () => {
  test("labels the derived overdue state", () => {
    render(<StatusBadge status="overdue" />);
    expect(screen.getByText("Overdue")).toBeDefined();
  });

  test("labels the stored ones", () => {
    const { container } = render(
      <>
        <StatusBadge status="draft" />
        <StatusBadge status="paid" />
      </>,
    );
    expect(within(container).getByText("Draft")).toBeDefined();
    expect(within(container).getByText("Paid")).toBeDefined();
  });
});
