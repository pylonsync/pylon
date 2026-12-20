import { describe, expect, test } from "bun:test";
import { fullText, sentText } from "../lib/outbox";

describe("sentText", () => {
  test("a short text shows in full", () => {
    expect(sentText({ id: "w1", kind: "update", rowId: "n1", data: { body: "Buy  milk\n" } })).toBe("Text: “Buy milk”");
    expect(sentText({ id: "w2", kind: "update", rowId: "n1", data: { title: "Plans" } })).toBe("Title: “Plans”");
  });

  test("two long texts that share a start differ in length and end", () => {
    const start = "Meeting notes for the quarterly planning session with the team. ";
    const a = sentText({ id: "w1", kind: "update", rowId: "n1", data: { body: `${start}First point.` } });
    const b = sentText({ id: "w2", kind: "update", rowId: "n1", data: { body: `${start}First point. Second point.` } });
    expect(a).toBe("Text, 76 characters: “Meeting notes for the quarterl … on with the team. First point.”");
    expect(b).toBe("Text, 90 characters: “Meeting notes for the quarterl … am. First point. Second point.”");
    expect(fullText({ id: "w2", kind: "update", rowId: "n1", data: { body: `${start}First point. Second point.` } })).toBe(
      `${start}First point. Second point.`,
    );
  });

  test("a short text has no full text to show", () => {
    expect(fullText({ id: "w1", kind: "update", rowId: "n1", data: { body: "Buy milk" } })).toBeNull();
  });

  test("an emoji counts as one character and is not cut in half", () => {
    const body = `${"a".repeat(29)}😀${"b".repeat(40)}`;
    const preview = sentText({ id: "w1", kind: "update", rowId: "n1", data: { body } });
    expect(preview).toBe(`Text, 70 characters: “${"a".repeat(29)}😀 … ${"b".repeat(30)}”`);
  });

  test("a restored note shows its text", () => {
    expect(sentText({ id: "w1", kind: "insert", rowId: "n1", data: { title: "Plans", body: "Draft" } })).toBe(
      "Text: “Draft”",
    );
  });

  test("a new empty note, a delete and a pin send no text", () => {
    expect(sentText({ id: "w1", kind: "insert", rowId: "n1", data: { title: "", body: "" } })).toBeNull();
    expect(sentText({ id: "w2", kind: "delete", rowId: "n1" })).toBeNull();
    expect(sentText({ id: "w3", kind: "update", rowId: "n1", data: { pinned: true } })).toBeNull();
  });
});
