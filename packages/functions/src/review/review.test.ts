// Review notes: pass reading, note storage and limits, element description,
// screenshot helpers, the loader injection, and that the built files the
// runtime embeds match this source.

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { IDBFactory, IDBKeyRange } from "fake-indexeddb";
import { Window } from "happy-dom";
import { buildCloudBodyChunk, buildCloudReviewChunk, reviewTargetUrl, streamWithHeadInjection } from "../ssr-runtime";
import { buildReview, OUT_DIR } from "./build";
import { describeElement, fullPath, nearbyText, queryDeep, reactComponents, shortName, shortPath } from "./describe";
import { addConsoleError, ERRORS_KEY, LIMITS, loadState, nextNumber, NOTES_KEY, OLD_NOTES_KEY, requestBody, type ReviewNote, saveState } from "./notes";
import { NEXT_PASS_KEY, PASS_KEY, passExpired, readPass, reviewLabel } from "./pass";
import { elementHtml, elementText, selectorFor, stableClass } from "./selector";
import { dataUrlBytes, shotScale, SHOT_MAX_WIDTH } from "./shot";
import { adoptOldShots, clearShots, deleteExpiredShots, deleteShot, getShot, OLD_SHOTS_UNTIL_KEY, putShot, SHOTS_UNTIL_KEY } from "./shot-store";
import { startReview } from "./toolbar";

const b64url = (s: string) => Buffer.from(s).toString("base64url");
const passOf = (payload: object) => `${b64url(JSON.stringify(payload))}.${b64url("signature")}`;

function dom(html: string): { window: Window; document: Document } {
  const window = new Window({ url: "https://shop.example.com/pricing" });
  window.document.body.innerHTML = html;
  return { window, document: window.document as unknown as Document };
}

describe("readPass", () => {
  const exp = Math.floor(Date.now() / 1000) + 3600;
  test("reads the name, person and expiry", () => {
    const info = readPass(passOf({ v: 1, name: "Garza Roofing", slug: "garza", via: "member", person: "Ana", hosts: [], exp }));
    expect(info).toEqual({ name: "Garza Roofing", person: "Ana", guest: false, exp });
    expect(reviewLabel(info!)).toBe("Reviewing Garza Roofing");
  });
  test("names a guest", () => {
    const info = readPass(passOf({ v: 1, name: "Garza Roofing", via: "link", person: "Sam", exp }))!;
    expect(info.guest).toBe(true);
    expect(reviewLabel(info)).toBe("Reviewing Garza Roofing as Sam");
  });
  test("falls back to the slug, then a plain name", () => {
    expect(readPass(passOf({ slug: "garza", exp }))!.name).toBe("garza");
    expect(readPass(passOf({ exp }))!.name).toBe("this app");
  });
  test("refuses what is not a pass", () => {
    expect(readPass(null)).toBeNull();
    expect(readPass("")).toBeNull();
    expect(readPass("nodot")).toBeNull();
    expect(readPass(`${b64url("not json")}.sig`)).toBeNull();
    expect(readPass(passOf({ name: "x" }))).toBeNull();
    expect(readPass(`${"a".repeat(9000)}.b`)).toBeNull();
  });
  test("expiry", () => {
    expect(passExpired({ name: "", person: "", guest: false, exp: 100 }, 100_000)).toBe(true);
    expect(passExpired({ name: "", person: "", guest: false, exp: 101 }, 100_000)).toBe(false);
  });
});

function note(n: number, extra: Partial<ReviewNote> = {}): ReviewNote {
  return {
    n,
    kind: "element",
    comment: "Fix it",
    intent: "fix",
    severity: "important",
    url: "/pricing",
    element: "button",
    elementPath: "button",
    fullPath: "html > body > button",
    selector: "button",
    text: "Go",
    html: "<button>Go</button>",
    cssClasses: [],
    attributes: {},
    accessibility: {},
    nearbyText: null,
    reactComponents: null,
    selectedText: null,
    isMultiSelect: false,
    elements: null,
    boundingBox: { x: 0, y: 0, width: 10, height: 10 },
    x: 0,
    y: 0,
    isFixed: false,
    scroll: { x: 0, y: 0 },
    viewport: { w: 1000, h: 800, dpr: 1 },
    shotId: null,
    shotError: null,
    ...extra,
  };
}

describe("notes", () => {
  test("survive a page load through storage, and broken entries are dropped", () => {
    const { window } = dom("");
    const storage = window.sessionStorage as unknown as Storage;
    saveState(storage, "p.s", { id: "r1", notes: [note(1), note(2)], consoleErrors: ["boom"] });
    const state = loadState(storage, "p.s");
    expect(state.id).toBe("r1");
    expect(state.notes.map((n) => n.n)).toEqual([1, 2]);
    storage.setItem(NOTES_KEY, JSON.stringify({ id: "r1", pass: "p.s", notes: [note(1), { n: 2, comment: "old shape" }, "junk"] }));
    expect(loadState(storage, "p.s").notes.map((n) => n.n)).toEqual([1]);
    storage.setItem(NOTES_KEY, "{not json");
    expect(loadState(storage, "p.s").notes).toEqual([]);
  });
  test("belong to the pass they were written under", () => {
    const { window } = dom("");
    const storage = window.sessionStorage as unknown as Storage;
    saveState(storage, "mine.s", { id: "r1", notes: [note(1)], consoleErrors: ["boom"] });
    const other = loadState(storage, "other.s");
    expect(other.notes).toEqual([]);
    expect(other.consoleErrors).toEqual([]);
    expect(other.id).not.toBe("r1");
  });
  test("of an older toolbar join the review of this tab once", () => {
    const { window } = dom("");
    const storage = window.sessionStorage as unknown as Storage;
    storage.setItem(OLD_NOTES_KEY, JSON.stringify([note(1, { hasShot: true }), note(3), "junk"]));
    storage.setItem(ERRORS_KEY, JSON.stringify(["boom"]));
    const state = loadState(storage, "p.s");
    expect(state.notes.map((n) => [n.n, n.hasShot])).toEqual([[1, true], [3, undefined]]);
    expect(state.consoleErrors).toEqual(["boom"]);
    expect(loadState(storage, "p.s")).toEqual(state);

    // An older toolbar ran in this tab again, and numbered its notes from 1.
    storage.setItem(OLD_NOTES_KEY, JSON.stringify([note(1, { comment: "later", hasShot: true })]));
    const merged = loadState(storage, "p.s");
    expect(merged.id).toBe(state.id);
    expect(merged.notes.map((n) => [n.n, n.comment, n.hasShot])).toEqual([[1, "Fix it", true], [3, "Fix it", undefined], [4, "later", false]]);
  });
  test("numbers keep climbing after a delete", () => {
    expect(nextNumber([])).toBe(1);
    expect(nextNumber([note(1), note(4)])).toBe(5);
  });
  test("console errors are cut and only the newest kept", () => {
    let errors: string[] = [];
    for (let i = 0; i < 30; i++) errors = addConsoleError(errors, `e${i}`);
    expect(errors.length).toBe(LIMITS.consoleErrors);
    expect(errors[0]).toBe("e10");
    expect(addConsoleError([], "x".repeat(900))[0].length).toBe(LIMITS.consoleError);
  });
  test("the request body cuts fields to the limits and leaves out local ones", () => {
    const long = note(1, { comment: "c".repeat(3000), text: "t".repeat(400), selectedText: "s".repeat(400), hasShot: true, shotId: "shot_1" });
    const body = JSON.parse(requestBody("p.s", { id: "r1", notes: [long], consoleErrors: [] }, "ua"));
    expect(body.pass).toBe("p.s");
    expect(body.notes[0].comment.length).toBe(LIMITS.comment);
    expect(body.notes[0].text.length).toBe(LIMITS.text);
    expect(body.notes[0].selectedText.length).toBe(LIMITS.text);
    expect(body.notes[0].shotId).toBe("shot_1");
    expect("hasShot" in body.notes[0]).toBe(false);
    expect("origin" in body).toBe(false);
  });
});

describe("selectorFor", () => {
  test("is unique and prefers ids and test attributes", () => {
    const { document } = dom(`
      <main><section class="plans"><div class="card"><button class="cta">A</button></div><div class="card"><button class="cta">B</button></div></section>
      <button id="buy">Buy</button><a data-testid="help-link">Help</a></main>`);
    expect(selectorFor(document.getElementById("buy")!)).toBe("#buy");
    expect(selectorFor(document.querySelector("a")!)).toBe('a[data-testid="help-link"]');
    for (const b of Array.from(document.querySelectorAll("button.cta"))) {
      const sel = selectorFor(b);
      expect(document.querySelectorAll(sel).length).toBe(1);
      expect(document.querySelector(sel)).toBe(b);
    }
  });
  test("skips generated class names", () => {
    expect(stableClass("cta")).toBe(true);
    expect(stableClass("css-1x2y3z")).toBe(false);
    expect(stableClass("sc-bdVaJa")).toBe(false);
    expect(stableClass("hover:bg-blue-500")).toBe(false);
    expect(stableClass("_a1b2c3")).toBe(false);
  });
});

describe("describeElement", () => {
  test("records what an agent needs to find the element", () => {
    const { document } = dom(`<section class="plans"><p>Pro plan, billed monthly</p><div class="card"><button class="cta" data-testid="plan-cta" role="button" aria-pressed="false">Get started</button></div></section>`);
    const button = document.querySelector("button")!;
    const info = describeElement(button);
    expect(info.element).toBe("button");
    expect(info.elementPath).toBe("section.plans > div.card > button.cta");
    expect(fullPath(button)).toBe("html > body > section > div > button");
    expect(info.cssClasses).toEqual(["cta"]);
    expect(info.attributes).toEqual({ "data-testid": "plan-cta" });
    expect(info.accessibility).toEqual({ role: "button", "aria-pressed": "false" });
    expect(info.text).toBe("Get started");
    expect(nearbyText(button)).toContain("Pro plan");
    expect(shortPath(button, 2)).toBe("div.card > button.cta");
  });
  test("names elements for the hover label", () => {
    const { document } = dom(`<button>Book a call</button><a href="/x">Pricing</a><h2>Our team</h2><img alt="Team photo"><img><input placeholder="Email">`);
    expect(shortName(document.querySelector("button")!)).toBe('Button "Book a call"');
    expect(shortName(document.querySelector("a")!)).toBe('Link "Pricing"');
    expect(shortName(document.querySelector("h2")!)).toBe('Heading "Our team"');
    expect(shortName(document.querySelectorAll("img")[0]!)).toBe('Image "Team photo"');
    expect(shortName(document.querySelectorAll("img")[1]!)).toBe('Image "no alt text"');
    expect(shortName(document.querySelector("input")!)).toBe('Field "Email"');
  });
  test("reads the app's own React component names, not React's or file paths", () => {
    const { document } = dom(`<button>Go</button>`);
    const button = document.querySelector("button")!;
    function PricingPage() {}
    function PlanCard() {}
    const CTAButton = { render() {}, displayName: "CTAButton" };
    const fiber = {
      type: "button",
      return: { type: CTAButton, return: { type: PlanCard, return: { type: { name: "Suspense" }, return: { type: PricingPage, return: null } } } },
    };
    (button as unknown as Record<string, unknown>)["__reactFiber$abc123"] = fiber;
    expect(reactComponents(button)).toBe("PricingPage > PlanCard > CTAButton");
    expect(reactComponents(document.body)).toBeNull();
    // A minified production build: no names worth sending.
    function Oe() {}
    (document.body as unknown as Record<string, unknown>)["__reactFiber$abc123"] = { type: "body", return: { type: Oe, return: null } };
    expect(reactComponents(document.body)).toBeNull();
  });
  test("selects inside open shadow roots", () => {
    const { document } = dom(`<x-card id="card"></x-card>`);
    const host = document.getElementById("card")!;
    const shadow = host.attachShadow({ mode: "open" });
    shadow.innerHTML = `<div><button class="inner">Hi</button></div>`;
    const inner = shadow.querySelector("button")!;
    const info = describeElement(inner);
    expect(info.selector).toBe("#card >>> button.inner");
    expect(info.fullPath).toBe("html > body > x-card >>> div > button");
    (globalThis as { document?: unknown }).document = document;
    try {
      expect(queryDeep(info.selector)).toBe(inner);
    } finally {
      delete (globalThis as { document?: unknown }).document;
    }
  });
});

describe("screenshot helpers", () => {
  test("data URL size", () => {
    const raw = Buffer.from("x".repeat(1000));
    expect(dataUrlBytes(`data:image/jpeg;base64,${raw.toString("base64")}`)).toBe(1000);
  });
  test("scale keeps the image at most 1600 px wide and never above the screen", () => {
    expect(shotScale(1440, 2) * 1440).toBeLessThanOrEqual(SHOT_MAX_WIDTH);
    expect(shotScale(390, 3)).toBe(3);
    expect(shotScale(800, 1)).toBe(1);
  });
});

describe("loader injection", () => {
  const on = { PYLON_CLOUD_REVIEW: "https://board.stack0.dev/api/fn/submitReviewNotes" };
  test("only with an https target (or loopback http)", () => {
    expect(buildCloudReviewChunk({})).toBe("");
    expect(buildCloudReviewChunk({ PYLON_CLOUD_REVIEW: "http://board.stack0.dev/x" })).toBe("");
    expect(buildCloudReviewChunk({ PYLON_CLOUD_REVIEW: "not a url" })).toBe("");
    expect(reviewTargetUrl("http://localhost:4321/api/fn/x")).toBe("http://localhost:4321/api/fn/x");
    expect(buildCloudReviewChunk(on)).toBe('<script src="/_pylon/review-loader.js" async></script>');
  });
  test("never on a design render; alongside the badge otherwise", () => {
    expect(buildCloudBodyChunk(true, { ...on, PYLON_CLOUD_BADGE: "1" })).toBe("");
    const both = buildCloudBodyChunk(false, { ...on, PYLON_CLOUD_BADGE: "1" });
    expect(both).toContain("stack0.dev");
    expect(both).toContain("/_pylon/review-loader.js");
    expect(buildCloudBodyChunk(false, {})).toBe("");
  });
  async function render(html: string, body: string): Promise<string> {
    const reader = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(new TextEncoder().encode(html));
        c.close();
      },
    }).getReader();
    let out = "";
    await streamWithHeadInjection(reader, "", (t) => (out += t), body);
    return out;
  }
  test("goes before </body> of a full document, and nowhere in a fragment", async () => {
    const chunk = buildCloudBodyChunk(false, on);
    expect(await render("<html><head></head><body><p>Hi</p></body></html>", chunk)).toBe(`<html><head></head><body><p>Hi</p>${chunk}</body></html>`);
    expect(await render("<div>fragment</div>", chunk)).toBe("<div>fragment</div>");
  });
});

describe("element HTML", () => {
  test("holds no hidden inputs, form values, scripts or handlers", () => {
    const { document } = dom(
      `<form onsubmit="send('s1')"><input type="hidden" name="csrf" value="s2"><input name="email" value="s3" placeholder="Email">` +
        `<textarea>s4</textarea><script nonce="s5">s6</script><select><option value="s7">Dallas</option></select><button onclick="go('s8')">Save</button></form>`,
    );
    const form = document.querySelector("form")!;
    const html = elementHtml(form);
    expect(html).not.toMatch(/s[1-8]/);
    expect(html).toContain('placeholder="Email"');
    expect(html).toContain("Dallas");
    expect(html).toContain("Save</button>");
    expect(form.querySelector("textarea")!.textContent).toBe("s4");
    expect(elementHtml(document.querySelector("textarea")!)).not.toContain("s4");
    expect(elementText(document.querySelector("textarea")!)).toBe("");
    expect(elementHtml(document.querySelector("[name=csrf]")!)).not.toContain("s2");
  });
});

/** Runs `fn` with a browser page's globals: `window`'s, and a fresh IndexedDB. */
async function inPage(window: Window, fn: () => Promise<void> | void): Promise<void> {
  const names = ["document", "location", "sessionStorage", "localStorage", "DOMParser", "HTMLElement", "matchMedia", "getComputedStyle"] as const;
  const page: Record<string, unknown> = { window, indexedDB: new IDBFactory(), IDBKeyRange, setInterval: () => 0 };
  for (const name of names) {
    const value = (window as unknown as Record<string, unknown>)[name];
    page[name] = name === "matchMedia" || name === "getComputedStyle" ? (value as () => unknown).bind(window) : value;
  }
  const before = new Map(Object.keys(page).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)]));
  const consoleError = console.error;
  for (const [name, value] of Object.entries(page)) Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  try {
    await fn();
  } finally {
    console.error = consoleError;
    for (const [name, descriptor] of before) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete (globalThis as Record<string, unknown>)[name];
    }
  }
}

describe("stored screenshots", () => {
  test("belong to one review and end with its pass", async () => {
    await inPage(dom("").window, async () => {
      expect(await putShot("a", 1, "image a", 1000)).toBe(true);
      expect(await putShot("b", 1, "image b", 3000)).toBe(true);
      expect(await getShot("a", 1)).toBe("image a");
      expect(await getShot("b", 1)).toBe("image b");
      expect(localStorage.getItem(SHOTS_UNTIL_KEY)).toBe("3000");
      await deleteExpiredShots(2000);
      expect(await getShot("a", 1)).toBeNull();
      expect(await getShot("b", 1)).toBe("image b");
      await putShot("a", 2, "image a2", 9000);
      await clearShots("b");
      expect(await getShot("b", 1)).toBeNull();
      expect(await getShot("a", 2)).toBe("image a2");
      await deleteShot("a", 2);
      expect(await getShot("a", 2)).toBeNull();
    });
  });
});

describe("screenshots of an older toolbar", () => {
  /** Stores `images` as 0.22.110 does: plain strings by note number. */
  function storeOld(images: Record<number, string>): Promise<void> {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open("pylon-review", 1);
      req.onupgradeneeded = () => req.result.createObjectStore("shots");
      req.onerror = () => reject(req.error);
      req.onsuccess = () => {
        const tx = req.result.transaction("shots", "readwrite");
        for (const [n, image] of Object.entries(images)) tx.objectStore("shots").put(image, Number(n));
        tx.oncomplete = () => {
          req.result.close();
          resolve();
        };
      };
    });
  }

  /** Reads an image as 0.22.110 does. It opens version 1, which fails when the database is newer. */
  function getOld(n: number): Promise<unknown> {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open("pylon-review", 1);
      req.onerror = () => reject(req.error);
      req.onsuccess = () => {
        const get = req.result.transaction("shots", "readonly").objectStore("shots").get(n);
        get.onsuccess = () => {
          req.result.close();
          resolve(get.result);
        };
      };
    });
  }

  test("go to the review with their notes, and the others stay for the older toolbar", async () => {
    await inPage(dom("").window, async () => {
      await storeOld({ 1: "one", 2: "two" });
      const now = Date.now();
      await adoptOldShots("a", [1], now + 1000);
      await deleteExpiredShots(now);
      expect(await getShot("a", 1)).toBe("one");
      expect(await getShot("a", 2)).toBeNull();
      expect(await getOld(1)).toBeUndefined();
      expect(await getOld(2)).toBe("two");

      // A tab that was open during the upgrade stores one more.
      await storeOld({ 1: "its own" });
      await adoptOldShots("a", [1], now + 1000);
      expect(await getShot("a", 1)).toBe("one");
      expect(await getOld(1)).toBe("its own");

      await adoptOldShots("b", [1, 2], now + 5000);
      expect(await getShot("b", 1)).toBe("its own");
      expect(await getShot("b", 2)).toBe("two");
    });
  });

  test("end some days after the upgrade", async () => {
    await inPage(dom("").window, async () => {
      const loader = readFileSync(path.join(OUT_DIR, "review-loader.js"), "utf8");
      const loadPage = () => new Function("history", loader)(window.history);
      const names = async () => (await indexedDB.databases()).map((db) => db.name);
      const now = Date.now();
      await adoptOldShots("a", [1], now + 1000);
      expect(await names()).toEqual([]);
      expect(localStorage.getItem(OLD_SHOTS_UNTIL_KEY)).toBeNull();

      await storeOld({ 2: "two" });
      await adoptOldShots("a", [], now + 1000);
      const until = localStorage.getItem(OLD_SHOTS_UNTIL_KEY);
      expect(Number(until)).toBeGreaterThan(now + 6 * 24 * 60 * 60 * 1000);
      await adoptOldShots("a", [], now + 1000);
      expect(localStorage.getItem(OLD_SHOTS_UNTIL_KEY)).toBe(until);
      loadPage();
      expect(await names()).toEqual(["pylon-review"]);

      localStorage.setItem(OLD_SHOTS_UNTIL_KEY, String(now - 1));
      loadPage();
      for (let i = 0; i < 100 && (await names()).length > 0; i++) await Bun.sleep(5);
      expect(await names()).toEqual([]);
      expect(localStorage.getItem(OLD_SHOTS_UNTIL_KEY)).toBeNull();
    });
  });

  test("are in the review when the toolbar starts after the upgrade", async () => {
    const window = new Window({ url: "https://shop.example.com/" });
    await inPage(window, async () => {
      const pass = passOf({ name: "Acme", person: "Ana", exp: Math.floor(Date.now() / 1000) + 3600 });
      await storeOld({ 1: "one" });
      sessionStorage.setItem(PASS_KEY, pass);
      sessionStorage.setItem(OLD_NOTES_KEY, JSON.stringify([note(1, { hasShot: true })]));
      startReview();
      const state = loadState(sessionStorage, pass);
      expect(state.notes.map((n) => n.comment)).toEqual(["Fix it"]);
      for (let i = 0; i < 100 && !(await getShot(state.id, 1)); i++) await Bun.sleep(5);
      expect(await getShot(state.id, 1)).toBe("one");
    });
  });
});

describe("a second pass", () => {
  const exp = Math.floor(Date.now() / 1000) + 3600;
  const mine = passOf({ name: "Acme", person: "Ana", exp });
  const other = passOf({ name: "Acme", via: "link", person: "Sam", exp });
  const loader = readFileSync(path.join(OUT_DIR, "review-loader.js"), "utf8");
  const buttons = (window: Window) => {
    const root = window.document.getElementById("pylon-review-host")!.shadowRoot!;
    return Array.from(root.querySelectorAll("button")) as unknown as HTMLButtonElement[];
  };

  async function openedWith(url: string, check: (window: Window) => void): Promise<void> {
    const window = new Window({ url });
    await inPage(window, () => {
      sessionStorage.setItem(PASS_KEY, mine);
      saveState(sessionStorage, mine, { id: "r1", notes: [note(1)], consoleErrors: [] });
      new Function("history", loader)(window.history);
      expect(window.location.href).not.toContain("stack0_review");
      startReview();
      check(window);
    });
  }

  test("does not replace the review until the person agrees", async () => {
    await openedWith(`https://shop.example.com/?stack0_review=${other}`, (window) => {
      expect(sessionStorage.getItem(PASS_KEY)).toBe(mine);
      const [keep, start] = buttons(window);
      expect(keep.textContent).toBe("Keep this review");
      expect(start.textContent).toBe("Start the new review");
      keep.click();
      expect(sessionStorage.getItem(PASS_KEY)).toBe(mine);
      expect(sessionStorage.getItem(NEXT_PASS_KEY)).toBeNull();
      expect(loadState(sessionStorage, mine).notes.length).toBe(1);
    });
  });
  test("starts with no notes when the person agrees", async () => {
    await openedWith(`https://shop.example.com/?stack0_review=${other}`, (window) => {
      buttons(window)[1].click();
      expect(sessionStorage.getItem(PASS_KEY)).toBe(other);
      expect(sessionStorage.getItem(NOTES_KEY)).toBeNull();
      expect(loadState(sessionStorage, other).notes).toEqual([]);
    });
  });
  test("the same pass again asks nothing", async () => {
    await openedWith(`https://shop.example.com/?stack0_review=${mine}`, () => {
      expect(sessionStorage.getItem(NEXT_PASS_KEY)).toBeNull();
      expect(loadState(sessionStorage, mine).notes.length).toBe(1);
    });
  });
});

describe("built files", () => {
  test("the runtime embeds the current build of this source (run `bun run build:review`)", async () => {
    const built = await buildReview("");
    expect(readFileSync(path.join(OUT_DIR, "review.js"), "utf8")).toBe(built.toolbar);
    expect(readFileSync(path.join(OUT_DIR, "review-loader.js"), "utf8")).toBe(built.loader);
  }, 30_000);
  test("the loader leaves a visitor alone and never builds markup from strings", () => {
    const loader = readFileSync(path.join(OUT_DIR, "review-loader.js"), "utf8");
    expect(loader).toContain("stack0_review");
    expect(loader).toContain("__PYLON_REVIEW_VERSION__");
    expect(loader.length).toBeLessThan(1024);
    expect(loader).not.toContain("innerHTML");
  });
});
