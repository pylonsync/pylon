import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { GenerationDialog } from "../components/studio/generation-dialog";
import { PromptBar, type PromptBarProps } from "../components/studio/prompt-bar";
import type { GenerationRow } from "../lib/studio";

afterEach(cleanup);

const kinds = [
  { id: "image" as const, label: "Image" },
  { id: "audio" as const, label: "Audio" },
  { id: "video" as const, label: "Video" },
];

function bar(overrides: Partial<PromptBarProps> = {}) {
  const props: PromptBarProps = {
    prompt: "",
    onPromptChange: () => {},
    kind: "image",
    kinds,
    onKindChange: () => {},
    busy: false,
    error: null,
    placeholder: "Describe it",
    onGenerate: () => {},
    ...overrides,
  };
  return render(<PromptBar {...props} />);
}

test("Generate is off until there is a prompt", () => {
  bar();
  expect(screen.getByRole("button", { name: "Generate" }).getAttribute("aria-disabled")).toBe("true");
});

test("Cmd+Enter generates", () => {
  const onGenerate = mock(() => {});
  bar({ prompt: "a koi", onGenerate });
  fireEvent.keyDown(screen.getByLabelText("Prompt"), { key: "Enter", metaKey: true });
  expect(onGenerate).toHaveBeenCalledTimes(1);
});

test("picking a medium reports it", () => {
  const onKindChange = mock((_k: string) => {});
  bar({ onKindChange });
  fireEvent.click(screen.getByRole("button", { name: "Audio" }));
  expect(onKindChange).toHaveBeenCalledWith("audio");
});

test("an error shows under the prompt", () => {
  bar({ error: "Enter a prompt of 1000 characters or fewer." });
  expect(screen.getByText("Enter a prompt of 1000 characters or fewer.")).toBeDefined();
});

const row: GenerationRow = {
  id: "g1",
  userId: "u",
  kind: "image",
  prompt: "A neon koi",
  status: "done",
  resultUrl: "data:image/svg+xml,<svg/>",
  demo: false,
  createdAt: new Date().toISOString(),
};

test("the dialog shows the prompt and reuses it", async () => {
  const onReuse = mock((_g: GenerationRow) => {});
  render(<GenerationDialog g={row} onClose={() => {}} onReuse={onReuse} onDelete={async () => {}} />);
  expect(await screen.findByText("A neon koi", { selector: "p" })).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Reuse prompt" }));
  expect(onReuse).toHaveBeenCalledWith(row);
});

test("Delete asks first, then deletes", async () => {
  const onDelete = mock(async (_g: GenerationRow) => {});
  render(<GenerationDialog g={row} onClose={() => {}} onReuse={() => {}} onDelete={onDelete} />);
  fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
  const confirm = await screen.findByRole("alertdialog");
  expect(within(confirm).getByText("Delete this generation?")).toBeDefined();
  expect(onDelete).not.toHaveBeenCalled();
  fireEvent.click(within(confirm).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(onDelete).toHaveBeenCalledWith(row));
});
