import { afterEach, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { NoteEditor } from "../components/note-editor";
import type { NoteRow, NoteText } from "../lib/notes";
import type { SaveResult } from "../lib/use-autosave";

afterEach(cleanup);

const DELAY = 30;
const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

const base: NoteRow = {
  id: "n1",
  title: "Plan",
  body: "First line",
  pinned: false,
  updatedAt: new Date().toISOString(),
};

function setup(onSave = mock(async (_patch: Partial<NoteText>): Promise<SaveResult> => "saved")) {
  const props = {
    now: new Date(),
    onSave,
    onPinnedChange: () => {},
    onDuplicate: async () => {},
    onDelete: () => {},
    saveDelay: DELAY,
  };
  const view = render(<NoteEditor note={base} {...props} />);
  const title = screen.getByRole("textbox", { name: "Title" }) as HTMLTextAreaElement;
  const body = screen.getByRole("textbox", { name: "Note" }) as HTMLTextAreaElement;
  const update = (note: Partial<NoteRow>) => view.rerender(<NoteEditor note={{ ...base, ...note }} {...props} />);
  return { onSave, title, body, update, view };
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
