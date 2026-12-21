import { afterEach, expect, test } from "bun:test";
import { act, cleanup, renderHook } from "@testing-library/react";
import { useOpenWhenLoaded } from "../lib/open-when-loaded";

afterEach(cleanup);

function setup(currentId: string | null) {
  const opened: string[] = [];
  const view = renderHook(
    (props: { ids: string[]; currentId: string | null }) =>
      useOpenWhenLoaded({ ...props, navigate: (id) => opened.push(id), timeoutMs: 40 }),
    { initialProps: { ids: ["a"], currentId } },
  );
  return { opened, view };
}

test("opens the copy once the live query has it", () => {
  const { opened, view } = setup("a");
  act(() => view.result.current()("copy"));
  expect(opened).toEqual([]);
  view.rerender({ ids: ["a", "copy"], currentId: "a" });
  expect(opened).toEqual(["copy"]);
});

test("a move to another note cancels the open, also the fallback after the timeout", async () => {
  const { opened, view } = setup("a");
  act(() => view.result.current()("copy"));
  view.rerender({ ids: ["a", "b"], currentId: "b" });
  view.rerender({ ids: ["a", "b", "copy"], currentId: "b" });
  await act(() => new Promise((r) => setTimeout(r, 80)));
  expect(opened).toEqual([]);
});

test("a copy that arrives after the person moved away does not open", () => {
  const { opened, view } = setup("a");
  const open = view.result.current();
  view.rerender({ ids: ["a", "b"], currentId: "b" });
  // The request from note "a" ends now.
  act(() => open("copy"));
  view.rerender({ ids: ["a", "b", "copy"], currentId: "b" });
  expect(opened).toEqual([]);
});

test("a copy does not open after the person left the note and came back", () => {
  const { opened, view } = setup("a");
  const open = view.result.current();
  view.rerender({ ids: ["a", "b"], currentId: "b" });
  view.rerender({ ids: ["a", "b"], currentId: "a" });
  // The request from note "a" ends now, with "a" open again.
  act(() => open("copy"));
  view.rerender({ ids: ["a", "b", "copy"], currentId: "a" });
  expect(opened).toEqual([]);
});
