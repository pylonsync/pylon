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

export const NOTES_KEY = "pylon:review";
/** Where 0.22.110 and older keep the notes: an array, with no review id or pass. */
export const OLD_NOTES_KEY = "pylon:review-notes";
export const ERRORS_KEY = "pylon:review-errors";

export interface ReviewState {
  /** Random, made when a review starts. The screenshots are stored under it. */
  id: string;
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

export function newState(): ReviewState {
  return { id: crypto.randomUUID(), notes: [], consoleErrors: [] };
}

/**
 * The review this tab holds for `pass`. Notes written under another pass are
 * not returned, so they are never sent under this one. Notes that an older
 * toolbar left in this tab name no pass: they join this review.
 */
export function loadState(storage: Storage, pass: string): ReviewState {
  const stored = read<{ id?: unknown; pass?: unknown; notes?: unknown } | null>(storage, NOTES_KEY, null);
  const own = !!stored && typeof stored.id === "string" && stored.pass === pass;
  const old = read<unknown>(storage, OLD_NOTES_KEY, null);
  if (!own && !Array.isArray(old)) return newState();
  const consoleErrors = read<unknown>(storage, ERRORS_KEY, []);
  const state: ReviewState = {
    id: own ? (stored.id as string) : newState().id,
    notes: own && Array.isArray(stored.notes) ? stored.notes.filter(wellFormed) : [],
    consoleErrors: Array.isArray(consoleErrors) ? consoleErrors.filter((e): e is string => typeof e === "string") : [],
  };
  if (Array.isArray(old)) {
    for (const note of old.filter(wellFormed)) {
      const taken = state.notes.some((n) => n.n === note.n);
      // A screenshot is stored under its note's number, so a note that gets
      // another number goes without one.
      state.notes.push(taken ? { ...note, n: nextNumber(state.notes), hasShot: false } : note);
    }
    saveState(storage, pass, state);
  }
  return state;
}

export function saveState(storage: Storage, pass: string, state: ReviewState): void {
  try {
    storage.setItem(NOTES_KEY, JSON.stringify({ id: state.id, pass, notes: state.notes }));
    // `loadState` has added these to `state`.
    storage.removeItem(OLD_NOTES_KEY);
    storage.setItem(ERRORS_KEY, JSON.stringify(state.consoleErrors));
  } catch {
    // Storage full or off: the notes stay in memory for this page.
  }
}

export function clearState(storage: Storage): void {
  try {
    storage.removeItem(NOTES_KEY);
    storage.removeItem(OLD_NOTES_KEY);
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
