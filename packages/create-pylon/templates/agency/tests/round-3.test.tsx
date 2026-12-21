import { afterEach, describe, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ContactForm } from "../components/contact-form";
import { SidebarProvider } from "../components/ui/sidebar";
import { AccessProblem } from "../components/studio/access-problem";
import { ProjectSheet } from "../components/studio/project-sheet";
import { InvoiceSheet } from "../components/studio/invoice-sheet";
import { ClientDialog } from "../components/studio/client-dialog";
import { isEmailAddress, type ClientRow, type InvoiceRow, type ProjectRow } from "../lib/agency";
import { changedFields, featureMessage, nextInvoiceNumber } from "../lib/studio";

afterEach(cleanup);

const project: ProjectRow = {
  id: "p1",
  title: "Harbor",
  slug: "harbor",
  client: "Harbor Co",
  summary: "A site.",
  selected: false,
  published: true,
  order: 1,
  createdAt: "2026-01-01",
};
const client: ClientRow = { id: "c1", name: "Ada", status: "active", createdAt: "2026-01-01" };
const invoice: InvoiceRow = {
  id: "i1",
  number: "INV-001",
  clientId: "c1",
  clientName: "Ada",
  lineItems: JSON.stringify([{ description: "Design", quantity: 1, unitCents: 50000 }]),
  amountCents: 50000,
  status: "draft",
  createdAt: "2026-01-01",
};

describe("edit forms keep what was typed", () => {
  test("the project sheet keeps an edit when the project count changes", async () => {
    const onSave = mock(async () => {});
    const props = { open: true, project, onOpenChange: () => {}, onSave };
    const view = render(<ProjectSheet {...props} nextOrder={3} />);
    fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Harbor two" } });
    view.rerender(<ProjectSheet {...props} nextOrder={4} />);
    expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe("Harbor two");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSave).toHaveBeenCalled());
    expect(onSave.mock.calls[0]?.[1]).toEqual({ title: "Harbor two" });
  });

  test("the invoice sheet keeps an edit when the client list reloads", async () => {
    const onSave = mock(async () => {});
    const props = { open: true, invoice, projects: [], nextNumber: "INV-002", onOpenChange: () => {}, onSave };
    const view = render(<InvoiceSheet {...props} clients={[client]} />);
    fireEvent.change(screen.getByLabelText("Notes"), { target: { value: "Net 30" } });
    view.rerender(<InvoiceSheet {...props} clients={[{ ...client }]} />);
    expect((screen.getByLabelText("Notes") as HTMLTextAreaElement).value).toBe("Net 30");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSave).toHaveBeenCalled());
    expect(onSave.mock.calls[0]?.[1]).toEqual({ notes: "Net 30" });
  });

  test("the client dialog sends only the changed fields", async () => {
    const onSave = mock(async () => {});
    render(<ClientDialog open client={client} onOpenChange={() => {}} onSave={onSave} />);
    fireEvent.change(screen.getByLabelText("Company"), { target: { value: "Engines Ltd" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSave).toHaveBeenCalled());
    expect(onSave.mock.calls[0]?.[1]).toEqual({ company: "Engines Ltd" });
  });

  test("changedFields compares by value", () => {
    expect(changedFields({ a: "x", b: [1] }, { a: "x", b: [1] })).toEqual({});
    expect(changedFields({ a: "x", b: [1] }, { a: "y", b: [2] })).toEqual({ a: "y", b: [2] });
  });
});

describe("AccessProblem", () => {
  test("a denied account can sign out", () => {
    const onSignOut = mock(() => {});
    render(
      <SidebarProvider>
        <AccessProblem problem={{ kind: "denied" }} email="guest@example.com" onSignOut={onSignOut} />
      </SidebarProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(onSignOut).toHaveBeenCalledTimes(1);
  });

  test("a failed check can sign out", () => {
    const onSignOut = mock(() => {});
    render(
      <SidebarProvider>
        <AccessProblem problem={{ kind: "error", message: "Offline" }} email="" onSignOut={onSignOut} />
      </SidebarProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(onSignOut).toHaveBeenCalledTimes(1);
  });
});

describe("ContactForm", () => {
  const props = { projectTypes: ["Website"], budgets: ["$10k"], confirmation: "Sent." };

  test("the selects are disabled until the session is ready", () => {
    render(<ContactForm {...props} disabled onSubmit={async () => {}} />);
    for (const id of ["inquiry-type", "inquiry-budget"]) {
      const trigger = document.getElementById(id)!;
      expect(trigger.hasAttribute("disabled") || trigger.hasAttribute("data-disabled")).toBe(true);
    }
  });

  test("rejects a malformed email address", () => {
    const onSubmit = mock(async () => {});
    render(<ContactForm {...props} onSubmit={onSubmit} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ada" } });
    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ada@example..com" } });
    fireEvent.click(screen.getByRole("button", { name: "Send inquiry" }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getByText("Enter a valid email address, such as ada@example.com.")).toBeTruthy();
  });

  test("isEmailAddress follows the HTML rules", () => {
    expect(isEmailAddress("ada@example.com")).toBe(true);
    expect(isEmailAddress("ada+studio@mail.example.co")).toBe(true);
    expect(isEmailAddress("ada@example..com")).toBe(false);
    expect(isEmailAddress("ada@-example.com")).toBe(false);
    expect(isEmailAddress("ada@example")).toBe(false);
    expect(isEmailAddress("ada example@example.com")).toBe(false);
  });
});

describe("studio helpers", () => {
  test("a featured draft says it shows after publication", () => {
    expect(featureMessage({ title: "Harbor", published: false }, true)).toBe(
      "Harbor is featured. It shows on the homepage when you publish it.",
    );
    expect(featureMessage({ title: "Harbor", published: true }, true)).toBe("Harbor is on the homepage");
    expect(featureMessage({ title: "Harbor", published: true }, false)).toBe("Harbor is removed from the homepage");
  });

  test("the next invoice number keeps every digit", () => {
    expect(nextInvoiceNumber([{ number: "INV-20261216000000000" }])).toBe("INV-20261216000000001");
    expect(nextInvoiceNumber([{ number: "INV-009" }])).toBe("INV-010");
    // The number after 36 nines is too long to save, so the lowest free number is next.
    const longest = `INV-${"9".repeat(36)}`;
    expect(nextInvoiceNumber([{ number: longest }, { number: "INV-001" }])).toBe("INV-002");
  });
});
