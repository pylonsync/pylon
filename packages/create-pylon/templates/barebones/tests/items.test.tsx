import { afterEach, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ItemComposer } from "../components/item-composer";
import { ItemList } from "../components/item-list";

afterEach(cleanup);

// The components take data as props and report changes through callbacks, so
// these tests need no mocks. `app/(app)/items-client.tsx` owns `db`.

/** An `onAdd` that waits until the test refuses it. */
function refusable() {
  let refuse: (err: Error) => void = () => {};
  const onAdd = () =>
    new Promise<void>((_, reject) => {
      refuse = reject;
    });
  return { onAdd, refuse: (err: Error) => refuse(err) };
}

async function submit(text: string, onAdd: (text: string) => Promise<void>) {
  render(<ItemComposer onAdd={onAdd} />);
  const input = screen.getByLabelText("Item") as HTMLInputElement;
  fireEvent.change(input, { target: { value: text } });
  await act(async () => {
    fireEvent.submit(input.closest("form")!);
  });
  return input;
}

test("the composer sends the trimmed text and clears", async () => {
  const sent: string[] = [];
  const input = await submit("  Buy milk  ", async (text) => {
    sent.push(text);
  });
  expect(sent).toEqual(["Buy milk"]);
  expect(input.value).toBe("");
});

test("a refused add puts the text back in the input", async () => {
  const add = refusable();
  const input = await submit("Buy milk", add.onAdd);
  expect(input.value).toBe("");
  await act(async () => add.refuse(new Error("POLICY_DENIED")));
  expect(input.value).toBe("Buy milk");
});

test("a refused add keeps text typed while it was in flight", async () => {
  const add = refusable();
  const input = await submit("Buy milk", add.onAdd);
  fireEvent.change(input, { target: { value: "Call Sam" } });
  await act(async () => add.refuse(new Error("POLICY_DENIED")));
  expect(input.value).toBe("Call Sam");
});

test("an empty list says how to add the first item", () => {
  render(<ItemList items={[]} loading={false} onDelete={async () => {}} />);
  expect(screen.getByText("No items")).toBeDefined();
});

test("delete asks first, then reports the item", async () => {
  const deleted: string[] = [];
  render(
    <ItemList
      items={[{ id: "i1", text: "Buy milk" }]}
      loading={false}
      onDelete={async (item) => {
        deleted.push(item.id);
      }}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Delete Buy milk" }));
  expect(deleted).toEqual([]);
  const confirm = await screen.findByRole("button", { name: "Delete" });
  await act(async () => {
    fireEvent.click(confirm);
  });
  await waitFor(() => expect(deleted).toEqual(["i1"]));
});
