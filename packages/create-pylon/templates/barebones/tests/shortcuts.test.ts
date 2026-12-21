import { expect, test } from "bun:test";
import { shortcutFor, type KeyInput } from "../lib/shortcuts";

const key = (over: Partial<KeyInput>): KeyInput => ({
  key: "",
  code: "",
  altKey: false,
  shiftKey: false,
  metaKey: false,
  ctrlKey: false,
  isComposing: false,
  defaultPrevented: false,
  editable: false,
  ...over,
});

test("Option+N on a Mac makes a note outside a text field", () => {
  expect(shortcutFor(key({ key: "Dead", code: "KeyN", altKey: true }))).toBe("new-note");
  expect(shortcutFor(key({ key: "n", code: "KeyN", altKey: true }))).toBe("new-note");
});

test("Option+N in a text field stays text input (ñ)", () => {
  expect(shortcutFor(key({ key: "Dead", code: "KeyN", altKey: true, editable: true }))).toBeNull();
  expect(shortcutFor(key({ key: "n", code: "KeyN", altKey: true, isComposing: true }))).toBeNull();
});

test("/ moves to search only outside a text field", () => {
  expect(shortcutFor(key({ key: "/", code: "Slash" }))).toBe("search");
  expect(shortcutFor(key({ key: "/", code: "Slash", editable: true }))).toBeNull();
});
