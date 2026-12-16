import { afterEach, describe, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { StockLevel } from "../components/stock-level";
import { MovementDialog, type MovementDraft } from "../components/movement-dialog";
import { MovementHistory } from "../components/movement-history";
import { ProductForm, saveError, type ProductDraft } from "../components/product-form";
import { ProductActions } from "../components/product-actions";
import { ProductsTable } from "../components/products-table";
import { EmptyState } from "../components/empty-state";
import type { Movement, Product } from "../lib/stock";

afterEach(cleanup);

// Tier 2: components. No mocking needed: they take data as props and report
// changes through callbacks, because the container owns `db`.

const products = [
  { id: "p1", sku: "CFE-001", name: "House Blend" },
  { id: "p2", sku: "PKG-011", name: "Lids" },
];

describe("StockLevel", () => {
  test("marks an empty shelf", () => {
    render(<StockLevel quantity={0} reorderPoint={5} />);
    expect(screen.getByText("out")).toBeDefined();
  });

  test("marks a level at the reorder point", () => {
    render(<StockLevel quantity={5} reorderPoint={5} />);
    expect(screen.getByText("low")).toBeDefined();
  });

  test("a healthy level is just the number", () => {
    const { container } = render(<StockLevel quantity={41} reorderPoint={5} />);
    expect(container.textContent).toBe("41");
  });
});

// Find a product in the picker by typing, then choose the match.
async function pickProduct(query: string, option: string) {
  const input = screen.getByLabelText("Product");
  await act(async () => {
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: query } });
  });
  const match = await screen.findByRole("option", { name: new RegExp(option) });
  await act(async () => {
    fireEvent.click(match);
  });
}

// Open the select that a label names, then pick the option with this text.
async function pick(label: string, option: string) {
  const id = screen.getByText(label, { selector: "label" }).getAttribute("for");
  const trigger = document.getElementById(id ?? "");
  if (!trigger) throw new Error(`no select for the label "${label}"`);
  await act(async () => {
    fireEvent.click(trigger);
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("option", { name: option }));
  });
}

async function submit(name: RegExp) {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name }));
  });
}

describe("MovementDialog", () => {
  const level = (id: string) => (id === "p1" ? 12 : 0);
  const open = (onRecord: (draft: MovementDraft) => void, defaultProductId?: string) =>
    render(
      <MovementDialog
        open
        products={products}
        currentLevel={level}
        defaultProductId={defaultProductId}
        onOpenChange={() => {}}
        onRecord={onRecord}
      />,
    );

  test("finds a product by SKU", async () => {
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft));
    await pickProduct("PKG", "Lids");
    expect(screen.getByText(/On hand 0/)).toBeDefined();
  });

  test("a sale is recorded as a negative delta from a positive input", async () => {
    // Asking someone to type "-3" is how you get a "+3" sale.
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft), "p1");
    await pick("Reason", "Sold");
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "3" } });
    await submit(/^record$/i);
    expect(recorded.map((d) => [d.productId, d.delta, d.reason])).toEqual([["p1", -3, "sold"]]);
  });

  test("a receipt is positive", async () => {
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft), "p1");
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "10" } });
    await submit(/^record$/i);
    expect(recorded.map((d) => d.delta)).toEqual([10]);
  });

  test("a stock count sets the level, so it sends the difference", async () => {
    // Counting a shelf produces "there are 9", not "adjust by -3".
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft), "p1");
    await pick("Reason", "Stock count");
    fireEvent.change(screen.getByLabelText("Counted"), { target: { value: "9" } });
    await submit(/^record$/i);
    expect(recorded.map((d) => d.delta)).toEqual([-3]);
  });

  test("refuses to take stock below zero", async () => {
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft), "p2");
    await pick("Reason", "Sold");
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "1" } });
    await submit(/^record$/i);
    expect(recorded).toEqual([]);
    expect(screen.getByText(/below zero/i)).toBeDefined();
  });

  test("shows what the level will become", () => {
    open(() => {}, "p1");
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "5" } });
    expect(screen.getByText(/On hand 12 → 17/)).toBeDefined();
  });

  test("nothing is recorded without a product", async () => {
    const recorded: MovementDraft[] = [];
    open((draft) => recorded.push(draft));
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "5" } });
    await submit(/^record$/i);
    expect(recorded).toEqual([]);
  });

  test("shows the server's refusal and stays open", async () => {
    open(() => {
      throw new Error("Only 12 in stock.");
    }, "p1");
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "5" } });
    await submit(/^record$/i);
    expect(screen.getByText("Only 12 in stock.")).toBeDefined();
  });

  test("renders nothing when closed", () => {
    render(
      <MovementDialog
        open={false}
        products={products}
        currentLevel={level}
        onOpenChange={() => {}}
        onRecord={() => {}}
      />,
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("ProductForm", () => {
  test("submits money in cents and counts in units", async () => {
    const saved: ProductDraft[] = [];
    render(<ProductForm submitLabel="Create product" onSubmit={(d) => saved.push(d)} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("SKU"), { target: { value: " TEA-009 " } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Sencha, 250g" } });
    fireEvent.change(screen.getByLabelText("Unit cost"), { target: { value: "4.10" } });
    fireEvent.change(screen.getByLabelText("Unit price"), { target: { value: "$9" } });
    fireEvent.change(screen.getByLabelText("Reorder at"), { target: { value: "6" } });
    await submit(/create product/i);
    expect(saved).toEqual([
      {
        sku: "TEA-009",
        name: "Sencha, 250g",
        category: null,
        unitCostCents: 410,
        unitPriceCents: 900,
        reorderPoint: 6,
      },
    ]);
  });

  test("refuses an amount it cannot read", async () => {
    const saved: ProductDraft[] = [];
    render(<ProductForm submitLabel="Create product" onSubmit={(d) => saved.push(d)} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("SKU"), { target: { value: "X" } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "X" } });
    fireEvent.change(screen.getByLabelText("Unit cost"), { target: { value: "four" } });
    await submit(/create product/i);
    expect(saved).toEqual([]);
    expect(screen.getByRole("alert")).toBeDefined();
  });

  test("an edit starts from the saved values", () => {
    const product: Product = {
      id: "p1",
      sku: "CFE-001",
      name: "House Blend",
      unitCostCents: 940,
      reorderPoint: 12,
    };
    render(<ProductForm product={product} submitLabel="Save" onSubmit={() => {}} onCancel={() => {}} />);
    expect((screen.getByLabelText("Unit cost") as HTMLInputElement).value).toBe("9.40");
    expect((screen.getByLabelText("Reorder at") as HTMLInputElement).value).toBe("12");
  });
});

describe("MovementHistory", () => {
  test("runs the balance back from the level now", () => {
    const movements: Movement[] = [
      { id: "m1", productId: "p1", delta: 20, reason: "received", createdAt: "2026-01-01T00:00:00Z" },
      { id: "m2", productId: "p1", delta: -5, reason: "sold", createdAt: "2026-01-02T00:00:00Z" },
    ];
    render(<MovementHistory movements={movements} quantity={15} actorName={() => null} />);
    const rows = within(screen.getByRole("table")).getAllByRole("row").slice(1);
    // Newest first: after the sale the shelf held 15, after the receipt 20.
    expect(rows[0].textContent).toContain("−5");
    expect(rows[0].textContent).toContain("15");
    expect(rows[1].textContent).toContain("+20");
    expect(rows[1].textContent).toContain("20");
  });

  test("says so when there are no movements", () => {
    render(<MovementHistory movements={[]} quantity={0} actorName={() => null} />);
    expect(screen.getByText("No movements")).toBeDefined();
  });
});

describe("ProductsTable", () => {
  const rows: Product[] = [{ id: "p1", sku: "CFE-001", name: "House Blend", reorderPoint: 5, unitCostCents: 100 }];

  test("a row opens its product", () => {
    const opened: string[] = [];
    render(
      <ProductsTable
        products={rows}
        levels={new Map([["p1", 3]])}
        empty={null}
        onOpen={(product) => opened.push(product.id)}
        actions={() => null}
      />,
    );
    fireEvent.click(screen.getByText("House Blend"));
    expect(opened).toEqual(["p1"]);
    expect(screen.getByText("low")).toBeDefined();
  });

  test("the row menu does not open the row, and keys still reach the window", async () => {
    const opened: string[] = [];
    const keys: string[] = [];
    const onKey = (event: KeyboardEvent) => keys.push(event.key);
    window.addEventListener("keydown", onKey);
    try {
      render(
        <ProductsTable
          products={rows}
          levels={new Map([["p1", 3]])}
          empty={null}
          onOpen={(product) => opened.push(product.id)}
          actions={(product) => (
            <ProductActions
              name={product.name}
              archived={false}
              onRecordMovement={() => {}}
              onEdit={() => {}}
              onArchive={async () => {}}
              onRestore={() => {}}
            />
          )}
        />,
      );
      const trigger = screen.getByRole("button", { name: "Actions for House Blend" });
      await act(async () => {
        fireEvent.click(trigger);
      });
      await act(async () => {
        fireEvent.click(screen.getByRole("menuitem", { name: /edit product/i }));
      });
      fireEvent.keyDown(trigger, { key: "Enter" });
      fireEvent.keyDown(trigger, { key: "k", metaKey: true });
      expect(opened).toEqual([]);
      expect(keys).toContain("k");
    } finally {
      window.removeEventListener("keydown", onKey);
    }
  });

  test("shows the empty state with no rows", () => {
    render(
      <ProductsTable
        products={[]}
        levels={new Map()}
        empty={<EmptyState title="No products" />}
        onOpen={() => {}}
        actions={() => null}
      />,
    );
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.getByText("No products")).toBeDefined();
  });
});

describe("saveError", () => {
  test("names a repeat SKU", () => {
    expect(saveError(new Error("Insert into Product failed: UNIQUE constraint failed: Product.sku"))).toBe(
      "Another product has this SKU.",
    );
    expect(saveError(new Error("Network error"))).toBe("Network error");
  });
});

describe("ProductActions", () => {
  test("archive asks first, then archives", async () => {
    let archived = 0;
    render(
      <ProductActions
        name="House Blend"
        archived={false}
        onRecordMovement={() => {}}
        onEdit={() => {}}
        onArchive={async () => {
          archived += 1;
        }}
        onRestore={() => {}}
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Actions for House Blend" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: /archive product/i }));
    });
    expect(archived).toBe(0);
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
    await submit(/^archive$/i);
    await waitFor(() => expect(archived).toBe(1));
  });

  test("a failed archive keeps the dialog open", async () => {
    render(
      <ProductActions
        name="House Blend"
        archived={false}
        onRecordMovement={() => {}}
        onEdit={() => {}}
        onArchive={async () => {
          throw new Error("Network error");
        }}
        onRestore={() => {}}
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Actions for House Blend" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: /archive product/i }));
    });
    await submit(/^archive$/i);
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
    expect(screen.getByRole("button", { name: /^archive$/i })).toBeDefined();
  });
});
