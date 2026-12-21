import { afterEach, describe, expect, test } from "bun:test";
import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { StockLevel } from "../components/stock-level";
import { MovementDialog, type MovementDraft } from "../components/movement-dialog";
import { MovementHistory } from "../components/movement-history";
import { ProductForm, saveError, type ProductDraft } from "../components/product-form";
import { ProductActions } from "../components/product-actions";
import { ArchiveProductDialog, type ArchiveTarget } from "../components/archive-product-dialog";
import { ProductsTable } from "../components/products-table";
import { ProductPicker } from "../components/product-picker";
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
  test("closes when the chosen product is archived, not when another one is", async () => {
    const closes: boolean[] = [];
    const gone: string[] = [];
    const dialog = (list: typeof products) => (
      <MovementDialog
        open
        products={list}
        currentLevel={() => 0}
        defaultProductId="p1"
        onOpenChange={(next) => closes.push(next)}
        onProductGone={() => gone.push("gone")}
        onRecord={() => {}}
      />
    );
    const view = render(dialog(products));
    await pickProduct("PKG", "Lids");
    // The product the dialog opened with leaves the list. The person chose
    // another one, so the dialog stays open.
    view.rerender(dialog(products.filter((p) => p.id !== "p1")));
    expect(closes).toEqual([]);
    view.rerender(dialog([]));
    expect(closes).toEqual([false]);
    expect(gone).toEqual(["gone"]);
  });

  // A movement request is in flight when a teammate archives its product.
  async function archiveDuringRecord(outcome: "commits" | "refused") {
    const gone: string[] = [];
    const closes: boolean[] = [];
    let settle: () => void = () => {};
    const onRecord = () =>
      new Promise<void>((resolve, reject) => {
        settle = outcome === "commits" ? resolve : () => reject(new Error("The product is archived."));
      });
    const dialog = (list: typeof products) => (
      <MovementDialog
        open
        products={list}
        currentLevel={() => 0}
        defaultProductId="p1"
        onOpenChange={(next) => closes.push(next)}
        onProductGone={() => gone.push("gone")}
        onRecord={onRecord}
      />
    );
    const view = render(dialog(products));
    fireEvent.change(screen.getByLabelText("Quantity"), { target: { value: "3" } });
    await submit(/^Record$/);
    view.rerender(dialog(products.filter((p) => p.id !== "p1")));
    // The answer is not in yet, so nothing is reported.
    expect(gone).toEqual([]);
    await act(async () => settle());
    return { gone, closes };
  }

  test("a movement that commits before the archive is not reported as lost", async () => {
    const { gone, closes } = await archiveDuringRecord("commits");
    expect(gone).toEqual([]);
    expect(closes).toEqual([false]);
  });

  test("a movement refused after the archive reports the loss once", async () => {
    const { gone } = await archiveDuringRecord("refused");
    expect(gone).toEqual(["gone"]);
  });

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

  test("an edit sends only the fields the person changed", async () => {
    // A teammate changes the cost while this form is open. Saving a new name
    // must not write the cost the form opened with.
    const product: Product = { id: "p1", sku: "CFE-001", name: "House Blend", unitCostCents: 940 };
    const saved: Array<Partial<ProductDraft>> = [];
    const view = render(
      <ProductForm product={product} submitLabel="Save" onSubmit={(d) => void saved.push(d)} onCancel={() => {}} />,
    );
    view.rerender(
      <ProductForm
        product={{ ...product, unitCostCents: 1000 }}
        submitLabel="Save"
        onSubmit={(d) => void saved.push(d)}
        onCancel={() => {}}
      />,
    );
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "House Blend, 1kg" } });
    await submit(/^save$/i);
    expect(saved).toEqual([{ name: "House Blend, 1kg" }]);
  });

  test("removing spaces from a saved value is a change", async () => {
    const saved: Partial<ProductDraft>[] = [];
    const spaced = { id: "p1", sku: " SKU-1 ", name: "Lids", category: " Paper " } as unknown as Product;
    render(<ProductForm product={spaced} submitLabel="Save" onSubmit={(d) => saved.push(d)} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("SKU"), { target: { value: "SKU-1" } });
    fireEvent.change(screen.getByLabelText("Category"), { target: { value: "Paper" } });
    await submit(/^save$/i);
    expect(saved).toEqual([{ sku: "SKU-1", category: "Paper" }]);
  });

  test("a space added to a saved value is not sent", async () => {
    // A teammate changes the category while this form is open. A trailing
    // space typed after the saved category must not write it back.
    const product = { id: "p1", sku: "SKU-1", name: "Lids", category: "Paper" } as Product;
    const saved: Partial<ProductDraft>[] = [];
    const view = render(
      <ProductForm product={product} submitLabel="Save" onSubmit={(d) => void saved.push(d)} onCancel={() => {}} />,
    );
    view.rerender(
      <ProductForm
        product={{ ...product, category: "Glass" }}
        submitLabel="Save"
        onSubmit={(d) => void saved.push(d)}
        onCancel={() => {}}
      />,
    );
    fireEvent.change(screen.getByLabelText("Category"), { target: { value: "Paper " } });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Lids, 12oz" } });
    await submit(/^save$/i);
    expect(saved).toEqual([{ name: "Lids, 12oz" }]);
  });

  test("an untouched field with saved spaces is not sent", async () => {
    const saved: Partial<ProductDraft>[] = [];
    const spaced = {
      id: "p1",
      sku: " SKU-1 ",
      name: "Lids",
      category: " Paper ",
      unitCostCents: 100,
      unitPriceCents: 200,
      reorderPoint: 3,
    } as unknown as Product;
    render(<ProductForm product={spaced} submitLabel="Save" onSubmit={(d) => saved.push(d)} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Lids, 12oz" } });
    await submit(/^save$/i);
    expect(saved).toEqual([{ name: "Lids, 12oz" }]);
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

  test("names a removed teammate from the movement", () => {
    const movements: Movement[] = [
      { id: "m1", productId: "p1", delta: 3, reason: "received", actorId: "gone", actorName: "Dana Lee" },
    ];
    render(<MovementHistory movements={movements} quantity={3} actorName={() => null} />);
    expect(screen.getByText("Dana Lee")).toBeDefined();
  });

  test("says so when there are no movements", () => {
    render(<MovementHistory movements={[]} quantity={0} actorName={() => null} />);
    expect(screen.getByText("No movements")).toBeDefined();
  });
});

describe("ProductPicker", () => {
  test("labels each product once per render, not once per product per product", () => {
    let reads = 0;
    const many = Array.from({ length: 1000 }, (_, index) => {
      const id = `p${index}`;
      return {
        get id() {
          reads += 1;
          return id;
        },
        sku: `SKU-${index}`,
        name: `Product ${index}`,
      };
    });
    render(<ProductPicker products={many} value="p999" onValueChange={() => {}} />);
    // A lookup per item scans the list again: about 500,000 reads.
    expect(reads).toBeLessThan(10_000);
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

describe("ArchiveProductDialog", () => {
  // The list removes an archived row at once, before the server answers. The
  // confirmation is held by the page, not the row, so it outlives the row.
  function Page({ archive }: { archive: (id: string) => Promise<void> }) {
    const [rows, setRows] = useState<Product[]>([
      { id: "p1", sku: "CFE-001", name: "House Blend" },
      { id: "p2", sku: "PKG-011", name: "Lids" },
    ]);
    const [target, setTarget] = useState<ArchiveTarget | null>(null);
    return (
      <>
        <ProductsTable
          products={rows}
          levels={new Map()}
          empty={null}
          onOpen={() => {}}
          actions={(product) => (
            <ProductActions
              name={product.name}
              archived={false}
              onRecordMovement={() => {}}
              onEdit={() => {}}
              onArchive={() => setTarget({ id: product.id, name: product.name })}
              onRestore={() => {}}
            />
          )}
        />
        <ArchiveProductDialog
          target={target}
          nameOf={(id) => rows.find((row) => row.id === id)?.name}
          onTargetChange={setTarget}
          onArchive={async (id) => {
            setRows((list) => list.filter((row) => row.id !== id));
            await archive(id);
          }}
        />
      </>
    );
  }

  async function askToArchive(name: string) {
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: `Actions for ${name}` }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: /archive product/i }));
    });
  }

  test("asks first, then archives and closes", async () => {
    const archived: string[] = [];
    render(<Page archive={async (id) => void archived.push(id)} />);
    await askToArchive("House Blend");
    expect(archived).toEqual([]);
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
    await submit(/^archive$/i);
    expect(archived).toEqual(["p1"]);
    await waitFor(() => expect(screen.queryByText("Archive House Blend?")).toBeNull());
  });

  test("stays open when the archive fails after the row has left the list", async () => {
    render(
      <Page
        archive={async () => {
          throw new Error("Network error");
        }}
      />,
    );
    await askToArchive("House Blend");
    await submit(/^archive$/i);
    expect(screen.queryByRole("button", { name: "Actions for House Blend" })).toBeNull();
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
    expect(screen.getByRole("button", { name: /^archive$/i })).toBeDefined();
  });
  test("shows a teammate's rename, and the opened name once the row is gone", () => {
    const target = { id: "p1", name: "House Blend" };
    const dialog = (live: string | undefined) => (
      <ArchiveProductDialog target={target} nameOf={() => live} onTargetChange={() => {}} onArchive={async () => {}} />
    );
    const view = render(dialog("House Blend"));
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
    view.rerender(dialog("House Blend, decaf"));
    expect(screen.getByText("Archive House Blend, decaf?")).toBeDefined();
    view.rerender(dialog(undefined));
    expect(screen.getByText("Archive House Blend?")).toBeDefined();
  });
});

