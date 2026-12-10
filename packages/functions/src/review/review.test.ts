// Review notes: pass reading, note storage and limits, element description,
// screenshot helpers, the loader injection, and that the built files the
// runtime embeds match this source.

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { Window } from "happy-dom";
import { buildCloudBodyChunk, buildCloudReviewChunk, reviewTargetUrl, streamWithHeadInjection } from "../ssr-runtime";
import { buildReview, OUT_DIR } from "./build";
import { describeElement, fullPath, nearbyText, queryDeep, reactComponents, shortName, shortPath } from "./describe";
import { addConsoleError, LIMITS, loadState, nextNumber, NOTES_KEY, requestBody, type ReviewNote, saveState } from "./notes";
import { passExpired, readPass, reviewLabel } from "./pass";
import { selectorFor, stableClass } from "./selector";
import { dataUrlBytes, shotScale, SHOT_MAX_WIDTH } from "./shot";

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
    saveState(storage, { notes: [note(1), note(2)], consoleErrors: ["boom"] });
    expect(loadState(storage).notes.map((n) => n.n)).toEqual([1, 2]);
    storage.setItem(NOTES_KEY, JSON.stringify([note(1), { n: 2, comment: "old shape" }, "junk"]));
    expect(loadState(storage).notes.map((n) => n.n)).toEqual([1]);
    storage.setItem(NOTES_KEY, "{not json");
    expect(loadState(storage).notes).toEqual([]);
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
    const body = JSON.parse(requestBody("p.s", { notes: [long], consoleErrors: [] }, "ua"));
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
