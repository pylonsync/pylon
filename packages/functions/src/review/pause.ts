// Pause: freezes the page's motion so a person can point at something that
// moves, and resumes it where it left off. CSS animations and transitions
// (a style rule), the Web Animations API (each running animation is paused
// and played again), animation loops driven by requestAnimationFrame
// (callbacks queued while paused run when it resumes), and playing videos.

const STYLE_ID = "pylon-review-pause";

interface Paused {
  animations: Animation[];
  videos: HTMLVideoElement[];
  queued: Array<FrameRequestCallback>;
  realRaf: typeof window.requestAnimationFrame;
}

let paused: Paused | null = null;

export function isPaused(): boolean {
  return paused !== null;
}

export function pauseMotion(): void {
  if (paused) return;
  const style = document.createElement("style");
  style.id = STYLE_ID;
  style.textContent = "*,*::before,*::after{animation-play-state:paused!important;transition:none!important;scroll-behavior:auto!important}";
  document.head.append(style);
  const animations = typeof document.getAnimations === "function" ? document.getAnimations().filter((a) => a.playState === "running") : [];
  animations.forEach((a) => a.pause());
  const videos = Array.from(document.querySelectorAll("video")).filter((v) => !v.paused);
  videos.forEach((v) => v.pause());
  const realRaf = window.requestAnimationFrame.bind(window);
  const queued: FrameRequestCallback[] = [];
  // A loop that asks for the next frame while paused waits for Resume.
  window.requestAnimationFrame = (cb: FrameRequestCallback) => {
    queued.push(cb);
    return -queued.length;
  };
  paused = { animations, videos, queued, realRaf };
}

/**
 * The real requestAnimationFrame while paused, for the toolbar's own
 * drawing; the page's loops stay held.
 */
export function ownFrame(cb: FrameRequestCallback): number {
  return (paused?.realRaf ?? window.requestAnimationFrame.bind(window))(cb);
}

export function resumeMotion(): void {
  if (!paused) return;
  const { animations, videos, queued, realRaf } = paused;
  paused = null;
  document.getElementById(STYLE_ID)?.remove();
  window.requestAnimationFrame = realRaf;
  for (const a of animations) {
    try {
      a.play();
    } catch {
      // The animation was removed while paused.
    }
  }
  for (const v of videos) void v.play().catch(() => {});
  for (const cb of queued) realRaf(cb);
}
