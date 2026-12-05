// `/_pylon/review.js`: starts the review toolbar once the page has loaded
// and hydrated, so the toolbar's host is added after the app's own render.

import { startReview } from "./toolbar";

function start(): void {
  const idle = (window as { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => void }).requestIdleCallback;
  if (idle) idle(startReview, { timeout: 1500 });
  else setTimeout(startReview, 200);
}

if (document.readyState === "complete") start();
else window.addEventListener("load", start, { once: true });
