// A note's screenshot: the visible page as the person saw it, with the
// note's pin and an outline around its element drawn on, as a JPEG data URL.
// Rendered in the browser (vendor/modern-screenshot.mjs) because the page
// may be behind a sign-in or have a menu open. The toolbar's own host is
// left out of the image.

import { domToCanvas } from "./vendor/modern-screenshot.mjs";

/** Widest image kept, in pixels. */
export const SHOT_MAX_WIDTH = 1600;
/** Largest image kept, in bytes. */
export const SHOT_MAX_BYTES = 2 * 1024 * 1024;
/** Longest a capture may take. */
export const SHOT_TIMEOUT_MS = 4000;

export type ShotResult = { ok: true; dataUrl: string } | { ok: false; reason: string };

/** Bytes a base64 data URL decodes to. */
export function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(",");
  const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
  const pad = b64.endsWith("==") ? 2 : b64.endsWith("=") ? 1 : 0;
  return Math.floor((b64.length * 3) / 4) - pad;
}

/** The scale that keeps the image at most SHOT_MAX_WIDTH wide, never above the screen's pixel ratio. */
export function shotScale(viewportWidth: number, dpr: number): number {
  return Math.max(0.1, Math.min(dpr || 1, SHOT_MAX_WIDTH / Math.max(1, viewportWidth)));
}

function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout")), ms);
    promise.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}

/** The pin and outline, drawn onto the cropped image. Coordinates are viewport CSS pixels. */
export function drawMark(ctx: CanvasRenderingContext2D, scale: number, rect: { x: number; y: number; w: number; h: number }, n: number, color = "#3b82f6"): void {
  ctx.save();
  ctx.scale(scale, scale);
  ctx.lineWidth = 2;
  ctx.strokeStyle = color;
  ctx.strokeRect(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2);
  const r = 11;
  const cx = Math.max(r + 2, rect.x);
  const cy = Math.max(r + 2, rect.y);
  ctx.beginPath();
  ctx.arc(cx, cy, r + 2, 0, Math.PI * 2);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.beginPath();
  ctx.arc(cx, cy, r, 0, Math.PI * 2);
  ctx.fillStyle = color;
  ctx.fill();
  ctx.fillStyle = "#ffffff";
  ctx.font = "600 12px ui-sans-serif, system-ui, sans-serif";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(String(n), cx, cy + 0.5);
  ctx.restore();
}

/**
 * The visible page with note `n` marked around `box` (viewport CSS pixels).
 * `host` (the toolbar) is left out. Resolves to a failure with a short reason
 * rather than throwing: a note is kept without a screenshot when this fails.
 */
export async function captureShot(box: { x: number; y: number; width: number; height: number }, n: number, host: Element, color?: string): Promise<ShotResult> {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const sx = window.scrollX;
  const sy = window.scrollY;
  const scale = shotScale(vw, window.devicePixelRatio);
  try {
    const doc = document.documentElement;
    // Rendered from the top of the page down to the bottom of the screen,
    // then cropped to the screen.
    const page = await withTimeout(
      domToCanvas(doc, {
        width: Math.max(doc.scrollWidth, vw),
        height: sy + vh,
        scale,
        backgroundColor: getComputedStyle(document.body).backgroundColor || "#ffffff",
        filter: (node: Node) => node !== host,
        timeout: SHOT_TIMEOUT_MS,
      }),
      SHOT_TIMEOUT_MS,
    );
    const out = document.createElement("canvas");
    out.width = Math.round(vw * scale);
    out.height = Math.round(vh * scale);
    const ctx = out.getContext("2d");
    if (!ctx) return { ok: false, reason: "no canvas" };
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, out.width, out.height);
    ctx.drawImage(page, Math.round(sx * scale), Math.round(sy * scale), out.width, out.height, 0, 0, out.width, out.height);
    drawMark(ctx, scale, { x: box.x, y: box.y, w: box.width, h: box.height }, n, color);
    for (const quality of [0.75, 0.6, 0.45]) {
      const dataUrl = out.toDataURL("image/jpeg", quality);
      if (dataUrlBytes(dataUrl) <= SHOT_MAX_BYTES) return { ok: true, dataUrl };
    }
    return { ok: false, reason: "too large" };
  } catch (e) {
    const message = e instanceof Error ? e.message : String(e);
    if (message === "timeout") return { ok: false, reason: "timed out" };
    if (/taint|cross-origin|SecurityError/i.test(message)) return { ok: false, reason: "blocked by a cross-origin image" };
    return { ok: false, reason: message.slice(0, 100) || "capture failed" };
  }
}
