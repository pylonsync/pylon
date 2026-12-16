import { describe, expect, test } from "bun:test";
import { Window } from "happy-dom";
import { buildDevHudChunk } from "./ssr-runtime";

// Runs the HUD script from the dev chunk in a fresh happy-dom window and
// returns the window and the HUD's outer box.
function mountHud(saved?: Record<string, string>) {
  const win = new Window({ width: 1200, height: 800 });
  for (const [k, v] of Object.entries(saved ?? {})) win.localStorage.setItem(k, v);
  const chunk = buildDevHudChunk({ cache: { verdict: "dynamic" } });
  const code = chunk.match(/<script>([\s\S]*)<\/script>$/)?.[1];
  if (!code) throw new Error("no HUD script in the chunk");
  win.document.body.innerHTML = "";
  new Function("globalThis", "setInterval", code)(win, () => 0);
  const pill = win.document.querySelector("button") as unknown as HTMLButtonElement;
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
