import { afterEach, expect, mock, test } from "bun:test";
// This project uses the classic JSX transform, so .tsx tests import React.
import React from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

afterEach(cleanup);

// The list reads Pylon's data hooks, so mock that module before the component
// is imported. Here the server refuses every insert.
mock.module("@pylonsync/react", () => ({
  db: {
    useQuery: () => ({ data: [], loading: false }),
    insert: () => Promise.reject(new Error("POLICY_DENIED")),
    delete: () => Promise.resolve(),
  },
}));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: React.ReactNode }) => <>{children}</>,
}));

test("a refused insert puts the text back in the input", async () => {
  const { ItemList } = await import("../app/(app)/items-client");
  render(<ItemList />);
  const input = screen.getByLabelText("Item") as HTMLInputElement;
  fireEvent.change(input, { target: { value: "Buy milk" } });
  await act(async () => {
    fireEvent.submit(input.closest("form")!);
  });
  expect(input.value).toBe("Buy milk");
});
