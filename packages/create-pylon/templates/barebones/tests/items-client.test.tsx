import { afterEach, expect, mock, test } from "bun:test";
// This project uses the classic JSX transform, so .tsx tests import React.
import React from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

afterEach(cleanup);

// The list reads Pylon's data hooks, so mock that module before the component
// is imported. Each insert waits for the test to refuse it.
let refuse: (err: Error) => void = () => {};
mock.module("@pylonsync/react", () => ({
  db: {
    useQuery: () => ({ data: [], loading: false }),
    insert: () =>
      new Promise((_, reject) => {
        refuse = reject;
      }),
    delete: () => Promise.resolve(),
  },
}));
mock.module("@pylonsync/client", () => ({
  EnsureGuest: ({ children }: { children: React.ReactNode }) => <>{children}</>,
}));

// The component logs the refused write; capture the log instead of printing it.
function captureErrors() {
  const original = console.error;
  const logged: unknown[] = [];
  console.error = (...args: unknown[]) => logged.push(args[0]);
  return () => {
    console.error = original;
    return logged;
  };
}

async function submit(text: string) {
  const { ItemList } = await import("../app/(app)/items-client");
  render(<ItemList />);
  const input = screen.getByLabelText("Item") as HTMLInputElement;
  fireEvent.change(input, { target: { value: text } });
  await act(async () => {
    fireEvent.submit(input.closest("form")!);
  });
  return input;
}

test("a refused insert puts the text back in the input", async () => {
  const restore = captureErrors();
  const input = await submit("Buy milk");
  expect(input.value).toBe("");
  await act(async () => refuse(new Error("POLICY_DENIED")));
  expect(input.value).toBe("Buy milk");
  expect(restore()).toHaveLength(1);
});

test("a refused insert keeps text typed while it was in flight", async () => {
  const restore = captureErrors();
  const input = await submit("Buy milk");
  fireEvent.change(input, { target: { value: "Call Sam" } });
  await act(async () => refuse(new Error("POLICY_DENIED")));
  expect(input.value).toBe("Call Sam");
  restore();
});
