/** The keys of a keydown event that the shortcuts read. */
export interface KeyInput {
  key: string;
  code: string;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  ctrlKey: boolean;
  isComposing: boolean;
  defaultPrevented: boolean;
  /** True when the event target is a text field. */
  editable: boolean;
}

/**
 * The shortcut a key press starts:
 * - Alt+N (Option+N on a Mac): a new note.
 * - "/": the search field.
 *
 * Neither starts in a text field. On a Mac, Option+N types a character
 * (such as ñ), so in a text field the key stays text input.
 */
export function shortcutFor(e: KeyInput): "new-note" | "search" | null {
  if (e.defaultPrevented || e.isComposing || e.metaKey || e.ctrlKey || e.editable) return null;
  // `code`, not `key`: on a Mac, Option+N gives the key "Dead".
  if (e.altKey && !e.shiftKey && e.code === "KeyN") return "new-note";
  if (e.key === "/" && !e.altKey) return "search";
  return null;
}

/** True when `target` is a field that takes text. */
export function isEditable(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  return !!el?.closest?.("input, textarea, select, [contenteditable='true']");
}
