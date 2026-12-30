// The review toolbar on a live app (`/_pylon/review.js`). A person with a
// review pass marks the page and writes notes; the runtime forwards them
// (`/_pylon/review/shots`, `/_pylon/review/notes`). Four ways to make a note
// while adding notes:
//
// - click an element (hover names it: a button by its text, a heading by its
//   words, an image by its alt text);
// - select text: the note quotes it;
// - Cmd/Ctrl-click several elements, or Shift-drag across them: one note for
//   the group (green pin);
// - Shift-drag over empty space: a note for that area (green pin).
//
// Pins: hover shows the note, click edits it, right-click deletes it. The
// page's own clicks are blocked while adding notes. Shortcuts while the
// toolbar is open, never while typing: C add notes, P pause motion, H hide
// pins, X clear, S send, Esc cancel or end. Everything draws inside one
// Shadow DOM host. No markup is built from strings that carry data: text goes
// in through textContent and the icons are parsed from constant SVG.

import { deepElementAt, describeElement, isFixed, queryDeep, shortName } from "./describe";
import {
  addConsoleError,
  clearState,
  type GroupElement,
  INTENTS,
  LIMITS,
  loadState,
  nextNumber,
  type NoteIntent,
  type NoteKind,
  type NoteSeverity,
  requestBody,
  type ReviewNote,
  type ReviewState,
  saveState,
  SEVERITIES,
} from "./notes";
import { NEXT_PASS_KEY, PASS_KEY, type PassInfo, passExpired, readPass, reviewLabel } from "./pass";
import { isPaused, ownFrame, pauseMotion, resumeMotion } from "./pause";
import { captureShot } from "./shot";
import { adoptOldShots, clearShots, deleteExpiredShots, deleteShot, getShot, putShot } from "./shot-store";
import { TOOLBAR_CSS } from "./toolbar-css";

const HOST_ID = "pylon-review-host";
const POSITION_KEY = "pylon:review-toolbar-position";
const COLOR_KEY = "pylon:review-pin-color";
const GROUP_COLOR = "#16a34a";
const PIN_COLORS = ["#3b82f6", "#8b5cf6", "#f97316", "#ec4899", "#0f172a"] as const;

const ICONS = {
  comment: '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><path d="M12 8v6M9 11h6"/>',
  pause: '<rect x="6" y="5" width="4" height="14" rx="1"/><rect x="14" y="5" width="4" height="14" rx="1"/>',
  play: '<path d="M7 5v14l11-7z"/>',
  eye: '<path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>',
  eyeOff: '<path d="M3 3l18 18"/><path d="M10.6 5.1A10.8 10.8 0 0 1 12 5c6.5 0 10 7 10 7a17.6 17.6 0 0 1-3.2 4.2M6.6 6.6A17.4 17.4 0 0 0 2 12s3.5 7 10 7a9.7 9.7 0 0 0 5.4-1.6"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2"/>',
  clear: '<path d="M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14"/>',
  settings: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/>',
  send: '<path d="m22 2-7 20-4-9-9-4z"/><path d="M22 2 11 13"/>',
  close: '<path d="M18 6 6 18M6 6l12 12"/>',
  grip: '<circle cx="9" cy="6" r="1"/><circle cx="15" cy="6" r="1"/><circle cx="9" cy="12" r="1"/><circle cx="15" cy="12" r="1"/><circle cx="9" cy="18" r="1"/><circle cx="15" cy="18" r="1"/>',
} as const;

/** A constant icon as an SVG element, parsed rather than set through innerHTML. */
function icon(name: keyof typeof ICONS): SVGElement {
  const markup = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${ICONS[name]}</svg>`;
  const svg = new DOMParser().parseFromString(markup, "image/svg+xml").documentElement;
  return document.importNode(svg, true) as unknown as SVGElement;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string> = {}, ...children: Array<Node | string>): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  node.append(...children);
  return node;
}

function pageUrl(): string {
  return location.pathname + location.search;
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

function local<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

function setLocal(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Not kept; it is only a preference.
  }
}

/** Board's message from an error body: `{ error: { message } }`, `{ error }` or `{ message }`. */
function errorText(data: { message?: unknown; error?: unknown }, fallback: string): string {
  if (typeof data.error === "string") return data.error;
  if (data.error && typeof data.error === "object" && typeof (data.error as { message?: unknown }).message === "string") {
    return (data.error as { message: string }).message;
  }
  return typeof data.message === "string" ? data.message : fallback;
}

function typingIn(e: Event): boolean {
  return e.composedPath().some((n) => n instanceof HTMLElement && (n.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(n.tagName)));
}

/** A pending note, before its comment is written. */
interface Draft {
  kind: NoteKind;
  targets: Element[];
  /** Viewport coordinates of what the note marks. */
  box: { x: number; y: number; width: number; height: number };
  selectedText: string | null;
}

/** Gives `state` the screenshots that an older toolbar stored for its notes. */
function adoptShots(state: ReviewState, until: number): Promise<void> {
  const numbers = state.notes.filter((note) => note.hasShot).map((note) => note.n);
  return adoptOldShots(state.id, numbers, until);
}

/** Deletes the notes and screenshots of the review under `pass`, and the pass. */
function dropReview(pass: string | null): void {
  try {
    if (pass) {
      const state = loadState(sessionStorage, pass);
      void adoptShots(state, 0).then(() => clearShots(state.id));
    }
    clearState(sessionStorage);
    sessionStorage.removeItem(PASS_KEY);
  } catch {
    // Already gone.
  }
}

/** A bar that asks whether the pass from the URL replaces the review of this tab. */
function askToSwitch(root: ShadowRoot, current: PassInfo, next: PassInfo, answer: (change: boolean) => void): void {
  const start = el("button", { class: "link" }, "Start the new review");
  start.addEventListener("click", () => answer(true));
  const keep = el("button", { class: "link" }, "Keep this review");
  keep.addEventListener("click", () => answer(false));
  const who = next.person ? `${next.name} as ${next.person}` : next.name;
  root.append(
    el(
      "div",
      { class: "bar expired", role: "alertdialog", "aria-label": "Start a new review?" },
      el("span", {}, `This link starts a review of ${who}. You are in a review of ${current.name}. A new review deletes the notes that you did not send.`),
      keep,
      start,
    ),
  );
}

export function startReview(): void {
  if (document.getElementById(HOST_ID)) return;
  let pass: string | null = null;
  let nextPass: string | null = null;
  try {
    pass = sessionStorage.getItem(PASS_KEY);
    nextPass = sessionStorage.getItem(NEXT_PASS_KEY);
  } catch {
    return;
  }
  const next = readPass(nextPass);
  if (nextPass) {
    const held = readPass(pass);
    const useNext = () => {
      dropReview(pass);
      sessionStorage.setItem(PASS_KEY, nextPass);
      sessionStorage.removeItem(NEXT_PASS_KEY);
    };
    if (!next || passExpired(next, Date.now())) {
      sessionStorage.removeItem(NEXT_PASS_KEY);
    } else if (!held || passExpired(held, Date.now())) {
      useNext();
      pass = nextPass;
    } else {
      const host = el("div", { id: HOST_ID });
      host.style.cssText = "position:fixed;inset:0;z-index:2147483647;pointer-events:none;";
      const root = host.attachShadow({ mode: "open" });
      root.append(el("style", {}, TOOLBAR_CSS));
      document.documentElement.append(host);
      askToSwitch(root, held, next, (change) => {
        if (change) useNext();
        else sessionStorage.removeItem(NEXT_PASS_KEY);
        host.remove();
        startReview();
      });
      return;
    }
  }
  const info = readPass(pass);
  if (!pass || !info) return;
  const reviewPass: string = pass;
  const passEnds = info.exp * 1000;

  const host = el("div", { id: HOST_ID });
  host.style.cssText = "position:fixed;inset:0;z-index:2147483647;pointer-events:none;";
  const root = host.attachShadow({ mode: "open" });
  root.append(el("style", {}, TOOLBAR_CSS));
  document.documentElement.append(host);

  if (passExpired(info, Date.now())) {
    dropReview(reviewPass);
    const close = el("button", { class: "icon", "aria-label": "Close" }, icon("close"));
    close.addEventListener("click", () => host.remove());
    root.append(el("div", { class: "bar expired", role: "status" }, "This review link has expired. Open the app again from Stack0 to review it.", close));
    return;
  }

  let state: ReviewState = loadState(sessionStorage, reviewPass);
  const shotsReady = adoptShots(state, passEnds).then(() => deleteExpiredShots(Date.now()));
  let commenting = false;
  let pinsHidden = false;
  let settingsOpen = false;
  let busy: string | null = null;
  let message: { text: string; href?: string; error?: boolean } | null = null;
  let confirm: "clear" | "close" | null = null;
  let pinColor: string = local<string>(COLOR_KEY, PIN_COLORS[0]);
  if (!(PIN_COLORS as readonly string[]).includes(pinColor)) pinColor = PIN_COLORS[0];
  let group: Element[] = [];
  const live = new Map<number, Element>();

  const outline = el("div", { class: "outline" });
  const tag = el("div", { class: "tag" });
  const groupMarks = el("div", { class: "marks" });
  const dragBox = el("div", { class: "dragbox" });
  const pins = el("div", { class: "pins" });
  const preview = el("div", { class: "preview", role: "tooltip" });
  const layer = el("div", { class: "layer" }, outline, tag, groupMarks, dragBox, pins, preview);
  const bar = el("div", { class: "bar", role: "toolbar", "aria-label": reviewLabel(info) });
  const status = el("div", { class: "status", role: "status", "aria-live": "polite" });
  const dock = el("div", { class: "dock" }, status, bar);
  root.append(layer, dock);

  // ---- Toolbar position (draggable, kept in localStorage) ----
  function placeDock(pos: { x: number; y: number } | null): void {
    if (!pos) {
      dock.style.left = "";
      dock.style.top = "";
      dock.classList.remove("moved");
      return;
    }
    const w = dock.offsetWidth || 360;
    const h = dock.offsetHeight || 48;
    const x = Math.min(Math.max(8, pos.x), window.innerWidth - w - 8);
    const y = Math.min(Math.max(8, pos.y), window.innerHeight - h - 8);
    dock.classList.add("moved");
    dock.style.left = `${x}px`;
    dock.style.top = `${y}px`;
  }

  function persist(): void {
    saveState(sessionStorage, reviewPass, state);
  }

  // ---- Console errors from here on, kept across the pages of the review ----
  const originalError = console.error.bind(console);
  console.error = (...args: unknown[]) => {
    state.consoleErrors = addConsoleError(state.consoleErrors, args.map((a) => (a instanceof Error ? a.message : String(a))).join(" "));
    persist();
    originalError(...args);
  };
  const onError = (e: ErrorEvent) => {
    state.consoleErrors = addConsoleError(state.consoleErrors, e.message || String(e.error));
    persist();
  };
  const onRejection = (e: PromiseRejectionEvent) => {
    const reason = e.reason;
    state.consoleErrors = addConsoleError(state.consoleErrors, `Unhandled rejection: ${reason instanceof Error ? reason.message : String(reason)}`);
    persist();
  };
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);

  // ---- Pins ----
  const colorOf = (note: ReviewNote) => (note.kind === "group" || note.kind === "area" ? GROUP_COLOR : pinColor);

  function pinPoint(note: ReviewNote): { x: number; y: number } {
    if (note.kind === "element" || note.kind === "text") {
      const known = live.get(note.n);
      const target = known?.isConnected ? known : note.selector ? queryDeep(note.selector) : null;
      if (target) {
        live.set(note.n, target);
        const r = target.getBoundingClientRect();
        if (r.width > 0 || r.height > 0) return { x: r.left, y: r.top };
      }
    }
    const b = note.boundingBox;
    return note.isFixed ? { x: b.x - note.scroll.x, y: b.y - note.scroll.y } : { x: b.x - window.scrollX, y: b.y - window.scrollY };
  }

  function placePins(): void {
    for (const pin of Array.from(pins.children) as HTMLElement[]) {
      const note = state.notes.find((n) => String(n.n) === pin.dataset.n);
      if (!note) continue;
      const p = pinPoint(note);
      pin.style.transform = `translate(${Math.round(p.x - 11)}px, ${Math.round(p.y - 11)}px)`;
    }
  }

  function renderPins(): void {
    pins.replaceChildren();
    pins.hidden = pinsHidden;
    for (const note of state.notes.filter((n) => n.url === pageUrl())) {
      const pin = el(
        "button",
        { class: `pin${note.shotError ? " noshot" : ""}`, "data-n": String(note.n), "aria-label": `Note ${note.n}: ${note.comment}. Click to edit, right-click to delete.` },
        String(note.n),
      );
      pin.style.background = colorOf(note);
      pin.addEventListener("click", (e) => {
        e.stopPropagation();
        hidePreview();
        const p = pinPoint(note);
        openBox(p.x, p.y + 16, null, note);
      });
      pin.addEventListener("contextmenu", (e) => {
        e.preventDefault();
        e.stopPropagation();
        hidePreview();
        removeNote(note.n);
      });
      pin.addEventListener("pointerenter", () => showPreview(note, pin));
      pin.addEventListener("pointerleave", hidePreview);
      pins.append(pin);
    }
    placePins();
  }

  function showPreview(note: ReviewNote, pin: HTMLElement): void {
    const what = note.kind === "text" && note.selectedText ? `“${note.selectedText}”` : note.kind === "group" ? plural(note.elements?.length ?? 0, "element", "elements") : note.kind === "area" ? "An area" : note.element ?? "";
    preview.replaceChildren(el("strong", {}, `${note.n}. ${note.intent} · ${note.severity}`), el("span", {}, note.comment), el("em", {}, what));
    const r = pin.getBoundingClientRect();
    preview.style.transform = `translate(${Math.round(Math.min(r.left, window.innerWidth - 260))}px, ${Math.round(r.bottom + 6)}px)`;
    preview.classList.add("on");
  }

  function hidePreview(): void {
    preview.classList.remove("on");
  }

  function removeNote(n: number): void {
    state = { ...state, notes: state.notes.filter((note) => note.n !== n) };
    live.delete(n);
    void deleteShot(state.id, n);
    persist();
    renderPins();
    render();
  }

  // ---- The bar ----
  function iconButton(name: keyof typeof ICONS, label: string, onClick: () => void, opts: { on?: boolean; disabled?: boolean } = {}): HTMLButtonElement {
    const b = el("button", { class: `icon${opts.on ? " on" : ""}`, "aria-label": label, title: label }, icon(name));
    if (opts.on !== undefined) b.setAttribute("aria-pressed", String(opts.on));
    b.disabled = !!opts.disabled;
    b.addEventListener("click", onClick);
    return b;
  }

  function render(): void {
    const count = state.notes.length;
    const grip = el("span", { class: "grip", "aria-hidden": "true", title: "Drag to move" }, icon("grip"));
    grip.addEventListener("pointerdown", startDrag);
    const label = el("span", { class: "label" }, reviewLabel(info!));
    const counter = el("span", { class: "count", "aria-label": plural(count, "note", "notes") }, String(count));
    const send = el("button", { class: "send", "aria-label": `Send ${plural(count, "note", "notes")} (S)` }, icon("send"), el("span", {}, busy ? "Sending" : "Send"));
    send.disabled = count === 0 || busy !== null;
    send.addEventListener("click", () => void sendNotes());
    bar.replaceChildren(
      grip,
      label,
      iconButton("comment", commenting ? "Stop adding notes (C)" : "Add notes (C)", () => setCommenting(!commenting), { on: commenting }),
      counter,
      iconButton(isPaused() ? "play" : "pause", isPaused() ? "Play the page (P)" : "Pause the page (P)", togglePause, { on: isPaused() }),
      iconButton(pinsHidden ? "eyeOff" : "eye", pinsHidden ? "Show pins (H)" : "Hide pins (H)", togglePins, { on: pinsHidden }),
      iconButton("clear", "Clear the notes (X)", askClear, { disabled: count === 0 || busy !== null }),
      iconButton("settings", "Settings", () => {
        settingsOpen = !settingsOpen;
        render();
      }, { on: settingsOpen }),
      send,
      el("span", { class: "sep", "aria-hidden": "true" }),
      iconButton("close", "End the review (Esc)", endReview),
    );

    status.replaceChildren();
    if (settingsOpen) {
      const swatches = el("div", { class: "swatches", role: "radiogroup", "aria-label": "Pin color" });
      for (const color of PIN_COLORS) {
        const s = el("button", { class: `swatch${color === pinColor ? " on" : ""}`, role: "radio", "aria-checked": String(color === pinColor), "aria-label": `Pin color ${color}` });
        s.style.background = color;
        s.addEventListener("click", () => {
          pinColor = color;
          setLocal(COLOR_KEY, color);
          renderPins();
          render();
        });
        swatches.append(s);
      }
      status.append(el("div", { class: "msg" }, el("span", { class: "muted" }, "Pin color"), swatches));
    } else if (confirm) {
      const yes = el("button", { class: "link" }, confirm === "clear" ? "Clear" : "End review");
      yes.addEventListener("click", () => (confirm === "clear" ? clearNotes() : finish()));
      const no = el("button", { class: "link" }, "Keep");
      no.addEventListener("click", () => {
        confirm = null;
        render();
      });
      const question = confirm === "clear" ? `Clear ${plural(count, "note", "notes")}?` : `End the review and drop ${plural(count, "note", "notes")}?`;
      status.append(el("div", { class: "msg" }, question, yes, no));
    } else if (busy) {
      status.append(el("div", { class: "msg" }, busy));
    } else if (message) {
      const line = el("div", { class: `msg${message.error ? " error" : ""}` }, message.text);
      if (message.href) line.append(" ", el("a", { href: message.href, target: "_blank", rel: "noopener" }, "Open in Board"));
      status.append(line);
    } else if (commenting) {
      const touch = matchMedia("(hover: none)").matches;
      status.append(
        el(
          "div",
          { class: "msg hint" },
          touch
            ? "Tap an element to add a note."
            : "Click an element. Select text to quote it. Cmd-click to group. Shift-drag for an area. Esc stops.",
        ),
      );
    }
  }

  function setCommenting(next: boolean): void {
    commenting = next;
    outline.classList.remove("on");
    tag.classList.remove("on");
    document.documentElement.style.cursor = next ? "crosshair" : "";
    if (!next) {
      group = [];
      renderGroupMarks();
      closeBox();
    }
    render();
  }

  function togglePause(): void {
    if (isPaused()) resumeMotion();
    else pauseMotion();
    render();
  }

  function togglePins(): void {
    pinsHidden = !pinsHidden;
    renderPins();
    render();
  }

  function askClear(): void {
    if (state.notes.length === 0) return;
    confirm = "clear";
    settingsOpen = false;
    render();
  }

  function clearNotes(): void {
    confirm = null;
    state = { ...state, notes: [] };
    live.clear();
    void clearShots(state.id);
    persist();
    message = null;
    renderPins();
    render();
  }

  // ---- Dragging the toolbar ----
  function startDrag(e: PointerEvent): void {
    e.preventDefault();
    const r = dock.getBoundingClientRect();
    const dx = e.clientX - r.left;
    const dy = e.clientY - r.top;
    const move = (ev: PointerEvent) => placeDock({ x: ev.clientX - dx, y: ev.clientY - dy });
    const up = () => {
      window.removeEventListener("pointermove", move, true);
      window.removeEventListener("pointerup", up, true);
      const d = dock.getBoundingClientRect();
      setLocal(POSITION_KEY, { x: Math.round(d.left), y: Math.round(d.top) });
    };
    window.addEventListener("pointermove", move, true);
    window.addEventListener("pointerup", up, true);
  }

  // ---- The note box ----
  let box: HTMLFormElement | null = null;
  let draft: Draft | null = null;
  function closeBox(): void {
    box?.remove();
    box = null;
    draft = null;
  }

  function chips<T extends string>(name: string, values: readonly T[], current: T, onPick: (v: T) => void): HTMLElement {
    const row = el("div", { class: "chips", role: "radiogroup", "aria-label": name });
    for (const value of values) {
      const chip = el("button", { type: "button", class: `chip${value === current ? " on" : ""}`, role: "radio", "aria-checked": String(value === current) }, value);
      chip.addEventListener("click", () => {
        onPick(value);
        for (const c of Array.from(row.children)) {
          c.classList.toggle("on", c === chip);
          c.setAttribute("aria-checked", String(c === chip));
        }
      });
      row.append(chip);
    }
    return row;
  }

  /** The note box at a point: a new note for `next`, or the note being edited. */
  function openBox(x: number, y: number, next: Draft | null, editing?: ReviewNote): void {
    closeBox();
    draft = next;
    let intent: NoteIntent = editing?.intent ?? "fix";
    let severity: NoteSeverity = editing?.severity ?? "important";
    const heading = editing
      ? `Note ${editing.n}`
      : next?.kind === "group"
        ? `${plural(next.targets.length, "element", "elements")} (Cmd-click to add more)`
        : next?.kind === "area"
          ? "An area"
          : next?.kind === "text"
            ? `“${(next.selectedText ?? "").slice(0, 60)}”`
            : next?.targets[0]
              ? shortName(next.targets[0])
              : "";
    const area = el("textarea", { rows: "3", maxlength: String(LIMITS.comment), placeholder: "What should change?", "aria-label": "Note" });
    area.value = editing?.comment ?? "";
    const row = el("div", { class: "row" });
    if (editing) {
      const del = el("button", { type: "button", class: "link danger" }, "Delete");
      del.addEventListener("click", () => {
        removeNote(editing.n);
        closeBox();
      });
      row.append(del);
    }
    const cancel = el("button", { type: "button", class: "ghost" }, "Cancel");
    cancel.addEventListener("click", () => {
      closeBox();
      if (!editing) {
        group = [];
        renderGroupMarks();
      }
    });
    row.append(el("span", { class: "grow" }), cancel, el("button", { type: "submit", class: "primary" }, editing ? "Save" : "Add note"));
    const form = el(
      "form",
      { class: "box", "aria-label": editing ? `Note ${editing.n}` : "New note" },
      el("div", { class: "what" }, heading),
      area,
      chips("Intent", INTENTS, intent, (v) => (intent = v)),
      chips("Severity", SEVERITIES, severity, (v) => (severity = v)),
      row,
    );
    box = form;
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      const comment = area.value.trim();
      if (!comment) {
        area.focus();
        return;
      }
      const pending = draft;
      closeBox();
      message = null;
      if (editing) {
        state = { ...state, notes: state.notes.map((n) => (n.n === editing.n ? { ...n, comment, intent, severity } : n)) };
        persist();
        renderPins();
        render();
      } else if (pending) {
        group = [];
        renderGroupMarks();
        void addNote(pending, comment, intent, severity);
      }
    });
    area.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeBox();
        group = [];
        renderGroupMarks();
      } else if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        form.requestSubmit();
      }
    });
    root.append(form);
    // Keep the box on screen: below the point when it fits, else above.
    const w = Math.min(340, window.innerWidth - 24);
    form.style.width = `${w}px`;
    const left = Math.min(Math.max(12, x - w / 2), window.innerWidth - w - 12);
    const height = form.offsetHeight || 190;
    const top = y + 12 + height > window.innerHeight - 90 ? Math.max(12, y - height - 12) : y + 12;
    form.style.transform = `translate(${Math.round(left)}px, ${Math.round(top)}px)`;
    area.focus();
  }

  /** Saves a note from a draft, then takes its screenshot with the toolbar hidden. */
  async function addNote(d: Draft, comment: string, intent: NoteIntent, severity: NoteSeverity): Promise<void> {
    if (state.notes.length >= LIMITS.notes) {
      message = { text: `A review holds ${LIMITS.notes} notes. Send these first.`, error: true };
      render();
      return;
    }
    const first = d.kind === "area" ? null : d.targets[0] ?? null;
    const info = first ? describeElement(first) : null;
    const fixed = first ? isFixed(first) : false;
    const sx = Math.round(window.scrollX);
    const sy = Math.round(window.scrollY);
    const elements: GroupElement[] | null =
      d.kind === "group"
        ? d.targets.slice(0, LIMITS.groupElements).map((t) => {
            const i = describeElement(t);
            return { element: i.element, elementPath: i.elementPath, selector: i.selector, text: i.text };
          })
        : null;
    const note: ReviewNote = {
      n: nextNumber(state.notes),
      kind: d.kind,
      comment,
      intent,
      severity,
      url: pageUrl(),
      element: info?.element ?? null,
      elementPath: info?.elementPath ?? null,
      fullPath: info?.fullPath ?? null,
      selector: info?.selector ?? null,
      text: info?.text ?? null,
      html: info?.html ?? null,
      cssClasses: info?.cssClasses ?? [],
      attributes: info?.attributes ?? {},
      accessibility: info?.accessibility ?? {},
      nearbyText: info?.nearbyText ?? null,
      reactComponents: info?.reactComponents ?? null,
      selectedText: d.selectedText,
      isMultiSelect: d.kind === "group",
      elements,
      boundingBox: { x: Math.round(d.box.x + sx), y: Math.round(d.box.y + sy), width: Math.round(d.box.width), height: Math.round(d.box.height) },
      x: Math.round((d.box.x / Math.max(1, window.innerWidth)) * 1000) / 10,
      y: Math.round(fixed ? d.box.y : d.box.y + sy),
      isFixed: fixed,
      scroll: { x: sx, y: sy },
      viewport: { w: window.innerWidth, h: window.innerHeight, dpr: window.devicePixelRatio || 1 },
      shotId: null,
      shotError: null,
    };
    if (first && (d.kind === "element" || d.kind === "text")) live.set(note.n, first);
    state = { ...state, notes: [...state.notes, note] };
    persist();
    renderPins();
    busy = "Taking a screenshot";
    render();
    host.style.visibility = "hidden";
    const shot = await captureShot(d.box, note.n, host, colorOf(note));
    host.style.visibility = "";
    const stored = shot.ok ? await putShot(state.id, note.n, shot.dataUrl, passEnds) : false;
    const patch: Partial<ReviewNote> = shot.ok ? (stored ? { hasShot: true } : { shotError: "could not keep the screenshot" }) : { shotError: shot.reason };
    state = { ...state, notes: state.notes.map((n) => (n.n === note.n ? { ...n, ...patch } : n)) };
    persist();
    busy = null;
    renderPins();
    render();
  }

  // ---- Group marks (Cmd/Ctrl-click) ----
  function unionBox(targets: Element[]): Draft["box"] {
    const rects = targets.map((t) => t.getBoundingClientRect());
    const x = Math.min(...rects.map((r) => r.left));
    const y = Math.min(...rects.map((r) => r.top));
    const right = Math.max(...rects.map((r) => r.right));
    const bottom = Math.max(...rects.map((r) => r.bottom));
    return { x, y, width: right - x, height: bottom - y };
  }

  function renderGroupMarks(): void {
    groupMarks.replaceChildren();
    for (const t of group) {
      const r = t.getBoundingClientRect();
      const m = el("div", { class: "mark" });
      m.style.transform = `translate(${r.left}px, ${r.top}px)`;
      m.style.width = `${r.width}px`;
      m.style.height = `${r.height}px`;
      groupMarks.append(m);
    }
  }

  // ---- Sending ----
  async function postJson(path: string, body: string): Promise<{ ok: boolean; data: Record<string, unknown> }> {
    // The runtime gives up on Stack0 after 10 s (30 s for a screenshot).
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 45_000);
    try {
      const res = await fetch(path, { method: "POST", headers: { "Content-Type": "application/json" }, body, credentials: "same-origin", signal: controller.signal });
      const data = (await res.json().catch(() => ({}))) as Record<string, unknown>;
      return { ok: res.ok, data };
    } catch {
      return { ok: false, data: { message: "Stack0 did not answer. Try again." } };
    } finally {
      clearTimeout(timer);
    }
  }

  /** Uploads each waiting screenshot, then posts the notes with their shot ids. */
  async function sendNotes(): Promise<void> {
    if (busy || state.notes.length === 0) return;
    message = null;
    confirm = null;
    settingsOpen = false;
    try {
      const waiting = state.notes.filter((n) => n.hasShot && !n.shotId);
      for (let i = 0; i < waiting.length; i++) {
        busy = `Uploading screenshots ${i + 1} of ${waiting.length}`;
        render();
        const note = waiting[i];
        await shotsReady;
        const image = await getShot(state.id, note.n);
        let patch: Partial<ReviewNote>;
        if (!image) {
          patch = { hasShot: false, shotError: "the screenshot was lost" };
        } else {
          const body = JSON.stringify({ pass: reviewPass, n: note.n, image });
          if (new Blob([body]).size > LIMITS.shotBody) {
            patch = { hasShot: false, shotError: "too large" };
          } else {
            const { ok, data } = await postJson("/_pylon/review/shots", body);
            patch =
              ok && typeof data.shotId === "string"
                ? { shotId: data.shotId }
                : { hasShot: false, shotError: errorText(data, "upload failed").slice(0, LIMITS.shotError) };
          }
        }
        state = { ...state, notes: state.notes.map((n) => (n.n === note.n ? { ...n, ...patch } : n)) };
        persist();
      }
      busy = `Sending ${plural(state.notes.length, "note", "notes")}`;
      render();
      const body = requestBody(reviewPass, state, navigator.userAgent);
      if (new Blob([body]).size > LIMITS.body) throw new Error("These notes are too large to send at once. Send some, then the rest.");
      const { ok, data } = await postJson("/_pylon/review/notes", body);
      if (!ok) throw new Error(errorText(data, "The notes did not send. Try again."));
      const sent = state.notes.length;
      await clearShots(state.id);
      state = { ...state, notes: [], consoleErrors: [] };
      live.clear();
      persist();
      message = { text: `Sent ${plural(sent, "note", "notes")}.`, href: typeof data.threadUrl === "string" ? data.threadUrl : undefined };
      commenting = false;
      document.documentElement.style.cursor = "";
      renderPins();
    } catch (e) {
      message = { text: e instanceof Error && e.message ? e.message : "The notes did not send. Try again.", error: true };
    } finally {
      busy = null;
      render();
    }
  }

  function endReview(): void {
    if (state.notes.length > 0 && confirm !== "close") {
      confirm = "close";
      settingsOpen = false;
      render();
      return;
    }
    finish();
  }

  function finish(): void {
    setCommenting(false);
    if (isPaused()) resumeMotion();
    console.error = originalError;
    window.removeEventListener("error", onError);
    window.removeEventListener("unhandledrejection", onRejection);
    dropReview(reviewPass);
    host.remove();
  }

  // ---- Pointer handling while adding notes ----
  const fromToolbar = (e: Event) => e.composedPath().includes(host);
  let press: { x: number; y: number; shift: boolean; dragging: boolean } | null = null;
  // Set when a press is not used (a screenshot was being taken), so the click
  // that ends it does not make a note either.
  let consumedByDrag = false;

  // The page's own handlers do not see the pointer while adding notes.
  // Default actions stay (so text can still be selected) except where a
  // click would act; those are stopped in the click handler.
  const block = (e: Event) => {
    if (!commenting || !host.isConnected || fromToolbar(e)) return;
    e.stopPropagation();
  };
  for (const type of ["pointerdown", "mousedown", "mouseup", "pointerup", "touchstart", "touchend", "dblclick", "contextmenu"]) {
    window.addEventListener(type, block, { capture: true });
  }
  window.addEventListener(
    "submit",
    (e) => {
      if (commenting && !fromToolbar(e)) {
        e.preventDefault();
        e.stopPropagation();
      }
    },
    { capture: true },
  );

  window.addEventListener(
    "pointerdown",
    (e) => {
      if (!commenting || !host.isConnected || fromToolbar(e) || e.button !== 0) return;
      if (busy) {
        consumedByDrag = true;
        return;
      }
      consumedByDrag = false;
      press = { x: e.clientX, y: e.clientY, shift: e.shiftKey, dragging: false };
      if (e.shiftKey) e.preventDefault();
    },
    { capture: true },
  );
  window.addEventListener(
    "pointermove",
    (e) => {
      if (!commenting || !host.isConnected) return;
      if (press?.shift) {
        const w = e.clientX - press.x;
        const h = e.clientY - press.y;
        if (!press.dragging && Math.hypot(w, h) > 6) press.dragging = true;
        if (press.dragging) {
          outline.classList.remove("on");
          tag.classList.remove("on");
          dragBox.classList.add("on");
          dragBox.style.transform = `translate(${Math.min(press.x, e.clientX)}px, ${Math.min(press.y, e.clientY)}px)`;
          dragBox.style.width = `${Math.abs(w)}px`;
          dragBox.style.height = `${Math.abs(h)}px`;
        }
        return;
      }
      if (box || fromToolbar(e)) return;
      const target = deepElementAt(e.clientX, e.clientY, host);
      if (!target) return;
      const r = target.getBoundingClientRect();
      outline.classList.add("on");
      outline.style.borderColor = pinColor;
      outline.style.transform = `translate(${r.left}px, ${r.top}px)`;
      outline.style.width = `${r.width}px`;
      outline.style.height = `${r.height}px`;
      tag.textContent = shortName(target);
      tag.classList.add("on");
      tag.style.transform = `translate(${Math.round(Math.max(4, r.left))}px, ${Math.round(r.top > 26 ? r.top - 24 : r.bottom + 4)}px)`;
    },
    { capture: true, passive: true },
  );
  window.addEventListener(
    "pointerup",
    (e) => {
      const p = press;
      press = null;
      if (!commenting || !p) return;
      // A drag that started on the page finishes wherever it ends, the toolbar included.
      if (p.shift && p.dragging) {
        consumedByDrag = true;
        dragBox.classList.remove("on");
        const region = { x: Math.min(p.x, e.clientX), y: Math.min(p.y, e.clientY), width: Math.abs(e.clientX - p.x), height: Math.abs(e.clientY - p.y) };
        const inside = elementsInside(region);
        if (inside.length >= 2) {
          group = inside;
          renderGroupMarks();
          openBox(region.x + region.width / 2, region.y + region.height, { kind: "group", targets: inside, box: region, selectedText: null });
        } else if (inside.length === 1) {
          openBox(region.x + region.width / 2, region.y + region.height, { kind: "element", targets: inside, box: rectOf(inside[0]), selectedText: null });
        } else {
          openBox(region.x + region.width / 2, region.y + region.height, { kind: "area", targets: [], box: region, selectedText: null });
        }
        return;
      }
      if (fromToolbar(e)) return;
      // A text selection made while adding notes becomes a quote.
      const sel = window.getSelection();
      const text = sel && !sel.isCollapsed ? sel.toString().replace(/\s+/g, " ").trim() : "";
      if (text && sel && sel.rangeCount > 0) {
        const range = sel.getRangeAt(0);
        const container = range.commonAncestorContainer;
        const owner = container instanceof Element ? container : container.parentElement;
        if (owner && !host.contains(owner)) {
          consumedByDrag = true;
          const r = range.getBoundingClientRect();
          openBox(r.left + r.width / 2, r.bottom, { kind: "text", targets: [owner], box: { x: r.left, y: r.top, width: r.width, height: r.height }, selectedText: text.slice(0, LIMITS.text) });
          sel.removeAllRanges();
        }
      }
    },
    { capture: true },
  );

  window.addEventListener(
    "click",
    (e) => {
      if (!commenting || !host.isConnected || fromToolbar(e)) return;
      e.preventDefault();
      e.stopPropagation();
      if (consumedByDrag) {
        consumedByDrag = false;
        return;
      }
      if (busy) return;
      const target = deepElementAt(e.clientX, e.clientY, host);
      if (!target) return;
      if (e.metaKey || e.ctrlKey) {
        group = group.includes(target) ? group.filter((t) => t !== target) : [...group, target].slice(0, LIMITS.groupElements);
        renderGroupMarks();
        if (group.length === 0) {
          closeBox();
          return;
        }
        const u = unionBox(group);
        openBox(u.x + u.width / 2, u.y + u.height, group.length === 1 ? { kind: "element", targets: group, box: rectOf(group[0]), selectedText: null } : { kind: "group", targets: group, box: u, selectedText: null });
        return;
      }
      group = [];
      renderGroupMarks();
      openBox(e.clientX, e.clientY, { kind: "element", targets: [target], box: rectOf(target), selectedText: null });
    },
    { capture: true },
  );

  function rectOf(t: Element): Draft["box"] {
    const r = t.getBoundingClientRect();
    return { x: r.left, y: r.top, width: r.width, height: r.height };
  }

  /** The outermost elements wholly inside a region, up to the group limit. */
  function elementsInside(region: Draft["box"]): Element[] {
    const all = Array.from(document.body.querySelectorAll("*")).filter((node) => {
      if (node === host || host.contains(node)) return false;
      const r = node.getBoundingClientRect();
      return r.width > 0 && r.height > 0 && r.left >= region.x && r.top >= region.y && r.right <= region.x + region.width && r.bottom <= region.y + region.height;
    });
    const outer = all.filter((node) => !all.some((other) => other !== node && other.contains(node)));
    return outer.slice(0, LIMITS.groupElements);
  }

  // ---- Shortcuts: only while open, never while typing in a field ----
  window.addEventListener(
    "keydown",
    (e) => {
      if (!host.isConnected) return;
      if (e.key === "Escape") {
        if (box) {
          closeBox();
          group = [];
          renderGroupMarks();
        } else if (settingsOpen || confirm) {
          settingsOpen = false;
          confirm = null;
          render();
        } else if (group.length > 0) {
          group = [];
          renderGroupMarks();
        } else if (commenting) {
          setCommenting(false);
        } else {
          endReview();
        }
        return;
      }
      if (typingIn(e) || e.metaKey || e.ctrlKey || e.altKey) return;
      const key = e.key.toLowerCase();
      if (key === "c") setCommenting(!commenting);
      else if (key === "p") togglePause();
      else if (key === "h") togglePins();
      else if (key === "x") askClear();
      else if (key === "s") void sendNotes();
      else return;
      e.preventDefault();
    },
    true,
  );

  // ---- Keeping pins in place ----
  let frame = 0;
  const schedule = () => {
    if (frame) return;
    frame = ownFrame(() => {
      frame = 0;
      placePins();
      if (group.length > 0) renderGroupMarks();
    });
  };
  window.addEventListener("scroll", schedule, { passive: true, capture: true });
  window.addEventListener("resize", () => {
    schedule();
    placeDock(local<{ x: number; y: number } | null>(POSITION_KEY, null));
  }, { passive: true });

  // A client-side navigation changes the page without a load: show that
  // page's pins.
  let lastUrl = pageUrl();
  setInterval(() => {
    if (!host.isConnected) return;
    if (pageUrl() !== lastUrl) {
      lastUrl = pageUrl();
      closeBox();
      group = [];
      renderGroupMarks();
      renderPins();
    }
  }, 500);

  renderPins();
  render();
  placeDock(local<{ x: number; y: number } | null>(POSITION_KEY, null));
}
