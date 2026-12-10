// Review notes: what each one records (field names from the open Agentation
// Format Schema 1.1 where they fit), the limits the server holds them to, and
// where they wait between pages (sessionStorage, so a review can cover
// several pages of the app in one tab). The contract is stack0-apps
// `apps/board/docs/review-notes.md`.

export type NoteKind = "element" | "text" | "group" | "area";
export type NoteIntent = "fix" | "change" | "question" | "approve";
export type NoteSeverity = "blocking" | "important" | "suggestion";

export const INTENTS: readonly NoteIntent[] = ["fix", "change", "question", "approve"];
export const SEVERITIES: readonly NoteSeverity[] = ["blocking", "important", "suggestion"];

export interface BoundingBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** One element of a group note. */
export interface GroupElement {
  element: string;
  elementPath: string;
  selector: string;
  text: string;
}

export interface ReviewNote {
  /** The pin's number, unique across the review. */
  n: number;
  kind: NoteKind;
  comment: string;
  intent: NoteIntent;
  severity: NoteSeverity;
  /** Path and query of the page the note is on. */
  url: string;
  element: string | null;
  /** A short readable CSS path. */
  elementPath: string | null;
  /** Every tag from the root. */
  fullPath: string | null;
  /** Unique on the page. */
  selector: string | null;
  text: string | null;
  html: string | null;
  cssClasses: string[];
  attributes: Record<string, string>;
  accessibility: Record<string, string>;
  nearbyText: string | null;
  reactComponents: string | null;
  selectedText: string | null;
  isMultiSelect: boolean;
  elements: GroupElement[] | null;
  /** Page coordinates; for an area note, the region. */
  boundingBox: BoundingBox;
  /** The box's left edge as a percent of the viewport width. */
  x: number;
  /** Px from the document top, or from the viewport top when `isFixed`. */
  y: number;
  isFixed: boolean;
  scroll: { x: number; y: number };
  viewport: { w: number; h: number; dpr: number };
  /** The uploaded screenshot, set at Send. */
  shotId: string | null;
  /** Why there is no screenshot, when the capture or the upload failed. */
  shotError: string | null;
  /** Local only, not sent: a screenshot waits in the shot store. */
  hasShot?: boolean;
}

/** What the server accepts; the runtime refuses more before forwarding. */
export const LIMITS = {
  notes: 50,
  comment: 2000,
  text: 300,
  html: 2000,
  path: 2000,
  groupElements: 20,
  consoleErrors: 20,
  consoleError: 500,
  /** Whole request body, in bytes. */
  body: 256 * 1024,
  /** A screenshot upload's body, in bytes. */
  shotBody: 3 * 1024 * 1024,
  shotError: 120,
} as const;

export const NOTES_KEY = "pylon:review-notes";
export const ERRORS_KEY = "pylon:review-errors";

export interface ReviewState {
  notes: ReviewNote[];
  consoleErrors: string[];
}

function read<T>(storage: Storage, key: string, fallback: T): T {
  try {
    const raw = storage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

/** A stored note from an older toolbar (or a broken one) is dropped rather than sent half-formed. */
function wellFormed(note: unknown): note is ReviewNote {
  const n = note as Partial<ReviewNote> | null;
  return !!n && typeof n.n === "number" && typeof n.comment === "string" && typeof n.kind === "string" && !!n.boundingBox;
}

export function loadState(storage: Storage): ReviewState {
  const notes = read<unknown[]>(storage, NOTES_KEY, []);
  const consoleErrors = read<unknown[]>(storage, ERRORS_KEY, []);
  return {
    notes: Array.isArray(notes) ? notes.filter(wellFormed) : [],
    consoleErrors: Array.isArray(consoleErrors) ? consoleErrors.filter((e): e is string => typeof e === "string") : [],
  };
}

export function saveState(storage: Storage, state: ReviewState): void {
  try {
    storage.setItem(NOTES_KEY, JSON.stringify(state.notes));
    storage.setItem(ERRORS_KEY, JSON.stringify(state.consoleErrors));
  } catch {
    // Storage full or off: the notes stay in memory for this page.
  }
}

export function clearState(storage: Storage): void {
  try {
    storage.removeItem(NOTES_KEY);
    storage.removeItem(ERRORS_KEY);
  } catch {
    // Nothing to clear.
  }
}

/** The next pin number. */
export function nextNumber(notes: readonly ReviewNote[]): number {
  return notes.reduce((max, note) => Math.max(max, note.n), 0) + 1;
}

/** Adds a console error, newest kept, each cut to the limit. */
export function addConsoleError(errors: readonly string[], message: string): string[] {
  const text = message.length > LIMITS.consoleError ? `${message.slice(0, LIMITS.consoleError - 1)}…` : message;
  return [...errors, text].slice(-LIMITS.consoleErrors);
}

function cut(s: string | null, max: number): string | null {
  return s === null ? null : s.length > max ? s.slice(0, max) : s;
}

/** A note as sent: every text field cut to its limit, local fields left out. */
export function noteForSend(note: ReviewNote): Omit<ReviewNote, "hasShot"> {
  const { hasShot: _local, ...sent } = note;
  return {
    ...sent,
    comment: cut(note.comment, LIMITS.comment) ?? "",
    url: cut(note.url, LIMITS.path) ?? "/",
    elementPath: cut(note.elementPath, LIMITS.path),
    fullPath: cut(note.fullPath, LIMITS.path),
    selector: cut(note.selector, LIMITS.path),
    text: cut(note.text, LIMITS.text),
    html: cut(note.html, LIMITS.html),
    nearbyText: cut(note.nearbyText, LIMITS.text),
    selectedText: cut(note.selectedText, LIMITS.text),
    elements: note.elements ? note.elements.slice(0, LIMITS.groupElements) : null,
    shotError: cut(note.shotError, LIMITS.shotError),
  };
}

/** The request body for `/_pylon/review/notes`. */
export function requestBody(pass: string, state: ReviewState, userAgent: string): string {
  const notes = state.notes.slice(0, LIMITS.notes).map(noteForSend);
  return JSON.stringify({ pass, notes, consoleErrors: state.consoleErrors.slice(-LIMITS.consoleErrors), userAgent: userAgent.slice(0, 500) });
}
