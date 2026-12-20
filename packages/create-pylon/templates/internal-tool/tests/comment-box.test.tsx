import { afterEach, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { CommentBox } from "../components/requests/comment-box";

afterEach(cleanup);

test("text typed while a comment is on its way stays in the box", async () => {
  let finish = () => {};
  const sent: string[] = [];
  render(
    <CommentBox
      onComment={(text) => {
        sent.push(text);
        return new Promise<void>((resolve) => (finish = resolve));
      }}
    />,
  );
  const box = screen.getByLabelText("Comment") as HTMLTextAreaElement;
  fireEvent.change(box, { target: { value: "First" } });
  await act(async () => {
    fireEvent.submit(box.form!);
  });
  fireEvent.change(box, { target: { value: "Second" } });
  await act(async () => finish());
  expect(sent).toEqual(["First"]);
  expect(box.value).toBe("Second");
});

test("the box empties when nothing was typed meanwhile", async () => {
  render(<CommentBox onComment={async () => {}} />);
  const box = screen.getByLabelText("Comment") as HTMLTextAreaElement;
  fireEvent.change(box, { target: { value: "Looks good" } });
  await act(async () => {
    fireEvent.submit(box.form!);
  });
  expect(box.value).toBe("");
});
