import { afterEach, describe, expect, test } from "bun:test";
import { Window } from "happy-dom";
import { buildDevHudChunk } from "./ssr-runtime";

// happy-dom shares HTMLElement.prototype across Window instances, so a test
// that fakes offsetHeight puts the original back after it runs.
const restores: Array<() => void> = [];
afterEach(() => {
  while (restores.length) restores.pop()!();
});

// Puts the dev chunk's JSON in a fresh happy-dom window, runs its HUD script,
// and returns the window, the pill and the HUD's outer box.
function mountHud(
  saved?: Record<string, string>,
  opts: { buildWarning?: string; dir?: string; bannerHeight?: number } = {},
) {
  const win = new Window({ width: 1200, height: 800 });
  if (opts.dir) win.document.documentElement.setAttribute("dir", opts.dir);
  if (opts.bannerHeight != null) {
    const h = opts.bannerHeight;
    const proto = win.HTMLElement.prototype;
    const original = Object.getOwnPropertyDescriptor(proto, "offsetHeight");
    Object.defineProperty(proto, "offsetHeight", { get: () => h, configurable: true });
    restores.push(() => {
      if (original) Object.defineProperty(proto, "offsetHeight", original);
      else delete (proto as { offsetHeight?: number }).offsetHeight;
    });
  }
  for (const [k, v] of Object.entries(saved ?? {})) win.localStorage.setItem(k, v);
  const chunk = buildDevHudChunk({ cache: { verdict: "dynamic" }, buildWarning: opts.buildWarning });
  // Parse the chunk in an inert <template>, so its scripts do not run here.
  const parsed = win.document.createElement("template");
  parsed.innerHTML = chunk;
  const scripts = Array.from(parsed.content.querySelectorAll("script"));
  const data = scripts.find((el) => el.id === "__PYLON_DEV__");
  const hud = scripts.find((el) => !el.hasAttribute("type") && !el.id);
  if (!data) throw new Error("no __PYLON_DEV__ data in the chunk");
  if (!hud?.textContent) throw new Error("no HUD script in the chunk");
  const code = hud.textContent;
  const info = win.document.createElement("script");
  info.id = "__PYLON_DEV__";
  info.setAttribute("type", "application/json");
  info.textContent = data.textContent;
  win.document.body.replaceChildren(info);
  new Function("globalThis", "setInterval", code)(win, () => 0);
  const pill = win.document.querySelector("button[title^='Pylon dev HUD']") as unknown as HTMLButtonElement;
  const box = pill.parentElement as HTMLElement;
  return { win, pill, box };
}

function pointer(win: Window, pill: HTMLElement, type: string, x: number, y: number) {
  pill.dispatchEvent(
    new win.PointerEvent(type, { clientX: x, clientY: y, button: 0, pointerId: 1, bubbles: true }) as unknown as Event,
  );
}

describe("dev HUD corner", () => {
  test("starts in the bottom-left corner", () => {
    const { box } = mountHud();
    expect(box.getAttribute("data-corner")).toBe("bottom-left");
    expect(box.style.left).toBe("12px");
    expect(box.style.bottom).toBe("12px");
  });

  test("a drag moves it to the nearest corner and keeps the choice", () => {
    const { win, pill, box } = mountHud();
    pointer(win, pill, "pointerdown", 40, 780);
    pointer(win, pill, "pointermove", 600, 400);
    pointer(win, pill, "pointermove", 1100, 60);
    pointer(win, pill, "pointerup", 1100, 60);
    expect(box.getAttribute("data-corner")).toBe("top-right");
    expect(box.style.right).toBe("12px");
    expect(box.style.top).toBe("12px");
    expect(box.style.left).toBe("auto");
    expect(box.style.transform).toBe("");
    expect(win.localStorage.getItem("pylon.hud.corner")).toBe("top-right");
  });

  test("the drag that moves it does not open the panel", () => {
    const { win, pill, box } = mountHud();
    const panel = box.firstElementChild as HTMLElement;
    pointer(win, pill, "pointerdown", 40, 780);
    pointer(win, pill, "pointermove", 1100, 780);
    pointer(win, pill, "pointerup", 1100, 780);
    pill.click();
    expect(panel.style.display).toBe("none");
    expect(box.getAttribute("data-corner")).toBe("bottom-right");
  });

  test("a click without movement opens the panel", () => {
    const { win, pill, box } = mountHud();
    const panel = box.firstElementChild as HTMLElement;
    pointer(win, pill, "pointerdown", 40, 780);
    pointer(win, pill, "pointermove", 42, 781);
    pointer(win, pill, "pointerup", 42, 781);
    pill.click();
    expect(panel.style.display).toBe("block");
    expect(box.getAttribute("data-corner")).toBe("bottom-left");
  });

  test("a tap after a touch drag that sent no click opens the panel", () => {
    const { win, pill, box } = mountHud();
    const panel = box.firstElementChild as HTMLElement;
    pointer(win, pill, "pointerdown", 40, 780);
    pointer(win, pill, "pointermove", 1100, 60);
    pointer(win, pill, "pointerup", 1100, 60);
    // No click after the drag. The next tap is a new press.
    pointer(win, pill, "pointerdown", 1100, 60);
    pointer(win, pill, "pointerup", 1100, 60);
    pill.click();
    expect(panel.style.display).toBe("block");
  });

  test("a top corner sits below the build warning banner", () => {
    const { box } = mountHud({ "pylon.hud.corner": "top-right" }, { buildWarning: "Tailwind failed", bannerHeight: 40 });
    expect(box.style.top).toBe("52px");
  });

  test("the HUD lays out left to right on a right-to-left page", () => {
    const { box } = mountHud(undefined, { dir: "rtl" });
    expect(box.style.direction).toBe("ltr");
  });

  test("a saved corner is used on the next page load", () => {
    const { box } = mountHud({ "pylon.hud.corner": "top-left" });
    expect(box.getAttribute("data-corner")).toBe("top-left");
    expect(box.style.flexDirection).toBe("column-reverse");
  });

  test("an unknown saved value falls back to bottom-left", () => {
    const { box } = mountHud({ "pylon.hud.corner": "middle" });
    expect(box.getAttribute("data-corner")).toBe("bottom-left");
  });
});

// Runs after the banner tests above: a faked offsetHeight must not reach
// a later window.
test("a banner test leaves other windows' element heights alone", () => {
  const win = new Window();
  expect(win.document.createElement("div").offsetHeight).toBe(0);
});
