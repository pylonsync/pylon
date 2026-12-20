import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { NoteEditor } from "../components/note-editor";
import type { NoteRow, NoteText } from "../lib/notes";
import type { SaveResult } from "../lib/use-autosave";

afterEach(() => {
  cleanup();
});

const DELAY = 30;
const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

const base: NoteRow = {
  id: "n1",
  title: "Plan",
  body: "First line",
  pinned: false,
  updatedAt: new Date().toISOString(),
};

function setup(
  onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => "saved"),
  onDuplicate = mock(async (_text: NoteText) => {}),
) {
  const props = {
    now: new Date(),
    onSave,
    onPinnedChange: () => {},
    onDuplicate,
    onDelete: () => {},
    saveDelay: DELAY,
  };
  const view = render(<NoteEditor note={base} {...props} />);
  const title = screen.getByRole("textbox", { name: "Title" }) as HTMLTextAreaElement;
  const body = screen.getByRole("textbox", { name: "Note" }) as HTMLTextAreaElement;
  const update = (note: Partial<NoteRow>) => view.rerender(<NoteEditor note={{ ...base, ...note }} {...props} />);
  return { onSave, onDuplicate, title, body, update, view };
}

test("sends only the changed field, once, after the typing stops", async () => {
  const { onSave, title } = setup();
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Pl" } });
  fireEvent.change(title, { target: { value: "Plans for May" } });
  expect(onSave).not.toHaveBeenCalled();
  await wait(DELAY * 3);
  expect(onSave).toHaveBeenCalledTimes(1);
  expect(onSave.mock.calls[0][0]).toEqual({ title: "Plans for May" });
  expect(screen.getByRole("status").textContent).toContain("Saved");
});

test("a remote change does not replace the text the user is typing", async () => {
  const { onSave, title, body, update } = setup();
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Typed here" } });
  // Another tab changes both fields before this tab saves.
  update({ title: "Remote title", body: "Remote body" });
  expect(title.value).toBe("Typed here");
  // The body is not in use and has no local change, so it takes the remote text.
  expect(body.value).toBe("Remote body");
  await wait(DELAY * 3);
  expect(onSave.mock.calls.map((call) => call[0])).toEqual([{ title: "Typed here" }]);
});

test("a focused field takes a remote change when the user leaves it without typing", async () => {
  const { onSave, body, update } = setup();
  fireEvent.focus(body);
  update({ body: "Remote body" });
  expect(body.value).toBe("First line");
  fireEvent.blur(body);
  expect(body.value).toBe("Remote body");
  await wait(DELAY * 3);
  expect(onSave).not.toHaveBeenCalled();
});

test("a failed save shows Not saved, and the next edit sends the text again", async () => {
  let fail = true;
  const onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => {
    if (fail) throw new Error("offline");
    return "saved";
  });
  const { title } = setup(onSave);
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Draft" } });
  await wait(DELAY * 3);
  expect(screen.getByRole("status").textContent).toContain("Not saved");
  fail = false;
  fireEvent.change(title, { target: { value: "Draft 2" } });
  await wait(DELAY * 3);
  expect(onSave.mock.calls.map((call) => call[0])).toEqual([{ title: "Draft" }, { title: "Draft 2" }]);
  expect(screen.getByRole("status").textContent).toContain("Saved");
});

test("the rollback of a failed save does not replace the text", async () => {
  let reject: (err: Error) => void = () => {};
  const onSave = mock(
    (_patch: Partial<NoteText>) => new Promise<SaveResult>((_resolve, rej) => (reject = rej)),
  );
  const { title, update } = setup(onSave);
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Draft" } });
  fireEvent.blur(title);
  // The optimistic write shows the text, then the server refuses it and the
  // row rolls back, before the save rejects.
  update({ title: "Draft" });
  update({ title: "Plan" });
  expect(title.value).toBe("Draft");
  await act(async () => reject(new Error("refused")));
  expect(title.value).toBe("Draft");
  expect(screen.getByRole("status").textContent).toContain("Not saved");
});

test("closing the editor saves the change at once", async () => {
  const { onSave, body, view } = setup();
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "Last words" } });
  view.unmount();
  await wait(0);
  expect(onSave.mock.calls.map((call) => call[0])).toEqual([{ body: "Last words" }]);
});

test("the echo of the editor's own save does not count as a remote change", async () => {
  const { onSave, title, update } = setup();
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "One" } });
  await wait(DELAY * 3);
  // The live query now has the saved value. The user keeps typing.
  update({ title: "One" });
  fireEvent.change(title, { target: { value: "One two" } });
  fireEvent.blur(title);
  await wait(DELAY * 3);
  expect(title.value).toBe("One two");
  expect(onSave.mock.calls.map((call) => call[0])).toEqual([{ title: "One" }, { title: "One two" }]);
});

test("the title stays on one line: a pasted line break becomes a space", async () => {
  const { onSave, title } = setup();
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Two\nlines" } });
  expect(title.value).toBe("Two lines");
  await wait(DELAY * 3);
  expect(onSave.mock.calls[0][0]).toEqual({ title: "Two lines" });
});

/** A save that waits until the test answers it. */
function slowSaves() {
  const calls: Array<{ patch: Partial<NoteText>; resolve: (r: SaveResult) => void; reject: (e: Error) => void }> = [];
  const onSave = mock(
    (patch: Partial<NoteText>) =>
      new Promise<SaveResult>((resolve, reject) => {
        calls.push({ patch, resolve, reject });
      }),
  );
  return { calls, onSave };
}

const status = () => screen.getByRole("status").textContent;

test("an edit during a slow save is sent at once, not after the earlier save", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two three" } });
  // The tab closes while the first save still waits for the server.
  window.dispatchEvent(new Event("pagehide"));
  await wait(0);
  expect(calls.map((c) => c.patch)).toEqual([{ body: "One" }, { body: "One two" }, { body: "One two three" }]);
  expect(status()).toContain("Saving");
  await act(async () => {
    for (const c of calls) c.resolve("saved");
  });
  expect(status()).toContain("Saved");
});

test("a slow save that fails after a later save worked does not mark the note as not saved", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two" } });
  await wait(DELAY * 3);
  await act(async () => calls[1].resolve("saved"));
  await act(async () => calls[0].reject(new Error("refused")));
  expect(status()).toContain("Saved");
  fireEvent.blur(body);
  await wait(DELAY * 3);
  // Nothing is dirty: the later save has the newer text.
  expect(calls).toHaveLength(2);
});

test("the last of several quick saves fails: Not saved, and the next blur sends the text again", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two" } });
  await wait(DELAY * 3);
  await act(async () => calls[0].resolve("saved"));
  await act(async () => calls[1].reject(new Error("refused")));
  expect(status()).toContain("Not saved");
  expect(body.value).toBe("One two");
  fireEvent.blur(body);
  await wait(0);
  expect(calls.map((c) => c.patch)).toEqual([{ body: "One" }, { body: "One two" }, { body: "One two" }]);
});

test("a refused early save does not undo later saves that sent the same text", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  for (const value of ["B", "C", "B"]) {
    fireEvent.change(body, { target: { value } });
    await wait(DELAY * 3);
  }
  expect(calls.map((c) => c.patch)).toEqual([{ body: "B" }, { body: "C" }, { body: "B" }]);
  await act(async () => calls[0].reject(new Error("refused")));
  await act(async () => calls[1].resolve("saved"));
  await act(async () => calls[2].resolve("saved"));
  expect(status()).toContain("Saved");
  fireEvent.blur(body);
  await wait(DELAY * 3);
  // The last save has the text: nothing is sent again.
  expect(calls).toHaveLength(3);
});

test("a save that ends while a newer edit waits for its save does not show Saved", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two" } });
  // The first save ends before the debounce of the second edit.
  await act(async () => calls[0].resolve("saved"));
  expect(calls).toHaveLength(1);
  expect(status()).toContain("Saving");
  await wait(DELAY * 3);
  await act(async () => calls[1].resolve("saved"));
  expect(status()).toContain("Saved");
});

test("a queued save that the server refuses later shows Not saved and keeps the text", async () => {
  let refuse: (err: Error) => void = () => {};
  const queued = new Promise<void>((_resolve, reject) => (refuse = reject));
  const onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => ({ queued }));
  const { body, update } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "Offline words" } });
  fireEvent.blur(body);
  await wait(0);
  expect(status()).toContain("Saved on this device");
  // The optimistic write, then the rollback when the server refuses it.
  update({ body: "Offline words" });
  update({ body: "First line" });
  expect(body.value).toBe("Offline words");
  await act(async () => refuse(new Error("refused")));
  expect(status()).toContain("Not saved");
  expect(body.value).toBe("Offline words");
  // The text is dirty again, so the next blur sends it.
  fireEvent.focus(body);
  fireEvent.blur(body);
  await wait(0);
  expect(onSave.mock.calls.map((c) => c[0])).toEqual([{ body: "Offline words" }, { body: "Offline words" }]);
});

test("a queued save shows Saved once the server applies it", async () => {
  let apply: () => void = () => {};
  const queued = new Promise<void>((resolve) => (apply = resolve));
  const onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => ({ queued }));
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "Offline words" } });
  fireEvent.blur(body);
  await wait(0);
  expect(status()).toContain("Saved on this device");
  await act(async () => apply());
  expect(status()).not.toContain("on this device");
  expect(status()).toContain("Saved");
});

test("Duplicate copies the text on screen, also when its save failed", async () => {
  const onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => {
    throw new Error("refused");
  });
  const { body, onDuplicate } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "Words the server does not have" } });
  fireEvent.blur(body);
  await wait(DELAY);
  expect(status()).toContain("Not saved");
  fireEvent.click(screen.getByRole("button", { name: "Note actions" }));
  await act(async () => {
    fireEvent.click(await screen.findByRole("menuitem", { name: "Duplicate" }));
  });
  expect(onDuplicate.mock.calls.map((c) => c[0])).toEqual([{ title: "Plan", body: "Words the server does not have" }]);
});

test("a save of two fields that the server takes in part sends only the refused field again", async () => {
  const onSave = mock(async (patch: Partial<NoteText>): Promise<SaveResult> => {
    if ("title" in patch) throw new Error("refused");
    return "saved";
  });
  const { title, body } = setup(onSave);
  fireEvent.change(title, { target: { value: "Refused title" } });
  fireEvent.change(body, { target: { value: "Taken body" } });
  await wait(DELAY * 3);
  expect(onSave.mock.calls.map((c) => c[0])).toEqual([{ title: "Refused title" }, { body: "Taken body" }]);
  expect(status()).toContain("Not saved");
  fireEvent.focus(title);
  fireEvent.blur(title);
  await wait(0);
  // The body the server took is not sent again.
  expect(onSave.mock.calls.map((c) => c[0]).slice(2)).toEqual([{ title: "Refused title" }]);
});

test("an edit that goes back to the saved text restores the save status", async () => {
  const { calls, onSave } = slowSaves();
  const { body } = setup(onSave);
  fireEvent.focus(body);
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  fireEvent.change(body, { target: { value: "One two" } });
  await act(async () => calls[0].resolve("saved"));
  expect(status()).toContain("Saving");
  // Back to the saved text before the debounce ends.
  fireEvent.change(body, { target: { value: "One" } });
  await wait(DELAY * 3);
  expect(calls).toHaveLength(1);
  expect(status()).toContain("Saved");
});
