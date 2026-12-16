import { expect, test } from "bun:test";
import { bodyPreview, copyTitle, groupNotes, matchesQuery, sortNotes, type NoteRow } from "../lib/notes";

function note(id: string, fields: Partial<NoteRow> = {}): NoteRow {
  return { id, title: "", body: "", pinned: false, ...fields };
}

const notes = [
  note("a", { title: "Groceries", body: "Milk\nEggs", updatedAt: "2026-03-01T10:00:00Z" }),
  note("b", { title: "Trip plan", body: "Book the TRAIN", pinned: true, updatedAt: "2026-03-02T10:00:00Z" }),
  note("c", { title: "Ideas", body: "", updatedAt: "2026-03-03T10:00:00Z" }),
  note("d", { title: "Old pin", pinned: true, updatedAt: "2026-01-01T10:00:00Z" }),
];

test("groupNotes puts pinned notes in their own group, newest edit first", () => {
  const { pinned, others } = groupNotes(notes, "");
  expect(pinned.map((n) => n.id)).toEqual(["b", "d"]);
  expect(others.map((n) => n.id)).toEqual(["c", "a"]);
});

test("search matches the title and the body, case-insensitive", () => {
  expect(groupNotes(notes, "train").pinned.map((n) => n.id)).toEqual(["b"]);
  expect(groupNotes(notes, "  EGGS ").others.map((n) => n.id)).toEqual(["a"]);
  expect(groupNotes(notes, "idea").others.map((n) => n.id)).toEqual(["c"]);
});

test("a search with no match returns two empty groups", () => {
  const { pinned, others } = groupNotes(notes, "zebra");
  expect(pinned).toEqual([]);
  expect(others).toEqual([]);
});

test("an empty search matches every note", () => {
  expect(notes.every((n) => matchesQuery(n, "   "))).toBe(true);
});

test("sortNotes uses createdAt when a note has no updatedAt, and keeps ties stable", () => {
  const sorted = sortNotes([
    note("y", { createdAt: "2026-03-05T00:00:00Z" }),
    note("x", { updatedAt: "2026-03-05T00:00:00Z" }),
    note("z", {}),
  ]);
  expect(sorted.map((n) => n.id)).toEqual(["x", "y", "z"]);
});

test("bodyPreview is the first line with text", () => {
  expect(bodyPreview("\n\n  First   line  \nsecond")).toBe("First line");
  expect(bodyPreview("")).toBe("");
});

test("copyTitle names the copy", () => {
  expect(copyTitle("Plan")).toBe("Plan copy");
  expect(copyTitle("   ")).toBe("Untitled copy");
});
