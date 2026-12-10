// What a note says about an element, in the field names of the open
// Agentation Format Schema 1.1 where they fit (no Agentation code is used):
// a short name for the hover label, the tag, a short and a full path, a
// unique selector, classes, testing and accessibility attributes, nearby
// text, and the app's own React component names from the fiber tree. An
// element inside an open shadow root gets a selector of the form
// `<host selector> >>> <selector inside the shadow root>`.

import { elementHtml, elementText, selectorFor, stableClass } from "./selector";

const KEPT_ATTRIBUTES = ["data-testid", "data-test", "data-qa", "data-cy", "data-component", "aria-label"] as const;

/** The shadow root `node` sits in, or null in the document. Duck-typed so it works in any realm. */
function shadowRootOf(node: Node): ShadowRoot | null {
  const root = node.getRootNode();
  return root.nodeType === 11 && (root as ShadowRoot).host ? (root as ShadowRoot) : null;
}

export interface ElementInfo {
  element: string;
  elementPath: string;
  fullPath: string;
  selector: string;
  text: string;
  html: string;
  cssClasses: string[];
  attributes: Record<string, string>;
  accessibility: Record<string, string>;
  nearbyText: string;
  reactComponents: string | null;
}

/** The element under a point, entering open shadow roots, skipping `host`. */
export function deepElementAt(x: number, y: number, host: Element): Element | null {
  let root: Document | ShadowRoot = document;
  let found: Element | null = null;
  for (let depth = 0; depth < 8; depth++) {
    const hit: Element | undefined = root.elementsFromPoint(x, y).find((el: Element) => el !== host && !host.contains(el));
    if (!hit || hit === found) break;
    found = hit;
    const shadow: ShadowRoot | null = hit.shadowRoot;
    if (!shadow) break;
    root = shadow;
  }
  return found;
}

/** "Button "Get started"", "Heading "Pricing"", "Image "Team photo"", else the tag. For the hover label. */
export function shortName(el: Element): string {
  const tag = el.tagName.toLowerCase();
  const text = (s: string | null | undefined, max = 40) => {
    const t = (s ?? "").replace(/\s+/g, " ").trim();
    return t.length > max ? `${t.slice(0, max - 1)}…` : t;
  };
  const role = el.getAttribute("role");
  const label = el.getAttribute("aria-label");
  if (tag === "img") return `Image "${text(el.getAttribute("alt")) || "no alt text"}"`;
  if (tag === "button" || role === "button") return `Button "${text(label || el.textContent)}"`;
  if (tag === "a") return `Link "${text(label || el.textContent)}"`;
  if (/^h[1-6]$/.test(tag)) return `Heading "${text(el.textContent)}"`;
  if (tag === "input" || tag === "textarea" || tag === "select") {
    const name = label || el.getAttribute("placeholder") || el.getAttribute("name");
    return `${tag === "select" ? "Select" : "Field"}${name ? ` "${text(name)}"` : ""}`;
  }
  if (label) return `${tag} "${text(label)}"`;
  const own = text(el.textContent, 30);
  return own ? `${tag} "${own}"` : tag;
}

/** Every tag from the root, crossing into shadow hosts as "host >>> inner". */
export function fullPath(el: Element): string {
  const parts: string[] = [];
  let node: Element | null = el;
  while (node) {
    parts.unshift(node.tagName.toLowerCase());
    const parent: Element | null = node.parentElement;
    if (parent) {
      node = parent;
      continue;
    }
    const host: Element | null = shadowRootOf(node)?.host ?? null;
    if (host) parts.unshift(">>>");
    node = host;
  }
  return parts.join(" > ").replace(/ > >>> > /g, " >>> ");
}

/** The last few steps of the path, with stable classes: "section.plans > div.card > button.cta". */
export function shortPath(el: Element, steps = 4): string {
  const parts: string[] = [];
  let node: Element | null = el;
  while (node && parts.length < steps && node.tagName !== "HTML" && node.tagName !== "BODY") {
    const classes = Array.from(node.classList).filter(stableClass).slice(0, 1);
    parts.unshift(node.tagName.toLowerCase() + classes.map((c) => `.${c}`).join(""));
    node = node.parentElement;
  }
  return parts.join(" > ");
}

/** A selector unique on the page; inside an open shadow root, prefixed by the host's. */
export function deepSelector(el: Element): string {
  const root = shadowRootOf(el);
  if (root) {
    const inner = selectorFor(el, root as unknown as Document);
    return `${deepSelector(root.host)} >>> ${inner}`;
  }
  return selectorFor(el);
}

/** Finds an element by a selector from `deepSelector`. */
export function queryDeep(selector: string): Element | null {
  let root: Document | ShadowRoot = document;
  let found: Element | null = null;
  for (const part of selector.split(" >>> ")) {
    try {
      found = root.querySelector(part);
    } catch {
      return null;
    }
    if (!found) return null;
    const shadow: ShadowRoot | null = found.shadowRoot;
    if (shadow) root = shadow;
  }
  return found;
}

/** Text around the element: its parent's text without the element's own, collapsed and cut. */
export function nearbyText(el: Element, max = 300): string {
  const own = (el.textContent ?? "").replace(/\s+/g, " ").trim();
  let parent = el.parentElement;
  for (let i = 0; i < 3 && parent; i++) {
    const all = (parent.textContent ?? "").replace(/\s+/g, " ").trim();
    const around = own ? all.replace(own, " ").replace(/\s+/g, " ").trim() : all;
    if (around.length >= 12 || !parent.parentElement) {
      return around.length > max ? `${around.slice(0, max - 1)}…` : around;
    }
    parent = parent.parentElement;
  }
  return "";
}

/** Whether the element or an ancestor stays put while the page scrolls. */
export function isFixed(el: Element): boolean {
  let node: Element | null = el;
  while (node && node !== document.documentElement) {
    const position = getComputedStyle(node).position;
    if (position === "fixed" || position === "sticky") return true;
    node = node.parentElement;
  }
  return false;
}

// Component names that are React's or a framework's, not the app's.
const FRAMEWORK_NAME = /^(Fragment|Suspense|StrictMode|Profiler|Provider|Consumer|Context|ErrorBoundary|Router|Route|Link|Head|Html|Body|Root|App|Outlet|Layout(Router|Segment)?|HotReload|ServerRoot|Pylon\w*|Client\w*|Inner\w*|Anonymous)$/;

// A minifier's name ("Oe", "A2", "Ht$1"): it would point an agent nowhere.
const MINIFIED_NAME = /^[A-Za-z][A-Za-z]?[0-9$_]*$/;

/**
 * The app's own React component names from the element up, outermost first:
 * "PricingPage > PlanCard > CTAButton". Read from the fiber React keeps on
 * the DOM node (`__reactFiber$…`); host elements and framework names are
 * skipped, and so are minified names, so a production build whose bundler
 * renames components gives null. Null too when the page is not React. Never
 * file paths.
 */
export function reactComponents(el: Element, max = 6): string | null {
  const key = Object.keys(el).find((k) => k.startsWith("__reactFiber$") || k.startsWith("__reactInternalInstance$"));
  if (!key) return null;
  type Fiber = { type?: unknown; return?: Fiber | null };
  let fiber: Fiber | null = (el as unknown as Record<string, Fiber | undefined>)[key] ?? null;
  const names: string[] = [];
  for (let i = 0; fiber && i < 200 && names.length < max; i++) {
    const type = fiber.type as { displayName?: string; name?: string; render?: { displayName?: string; name?: string } } | string | null | undefined;
    if (type && typeof type !== "string") {
      const name = type.displayName || type.name || type.render?.displayName || type.render?.name || "";
      if (/^[A-Z][A-Za-z0-9_]*$/.test(name) && !MINIFIED_NAME.test(name) && !FRAMEWORK_NAME.test(name) && names[0] !== name) names.unshift(name);
    }
    fiber = fiber.return ?? null;
  }
  return names.length > 0 ? names.join(" > ") : null;
}

function attributes(el: Element): Record<string, string> {
  const out: Record<string, string> = {};
  for (const name of KEPT_ATTRIBUTES) {
    const value = el.getAttribute(name);
    if (value !== null) out[name] = value.slice(0, 500);
  }
  return out;
}

function accessibility(el: Element): Record<string, string> {
  const out: Record<string, string> = {};
  const role = el.getAttribute("role");
  if (role) out.role = role.slice(0, 500);
  for (const attr of Array.from(el.attributes)) {
    if (attr.name.startsWith("aria-") && Object.keys(out).length < 16) out[attr.name] = attr.value.slice(0, 500);
  }
  return out;
}

/** Everything a note records about one element. */
export function describeElement(el: Element): ElementInfo {
  return {
    element: el.tagName.toLowerCase(),
    elementPath: shortPath(el),
    fullPath: fullPath(el),
    selector: deepSelector(el),
    text: elementText(el, 300),
    html: elementHtml(el, 2000),
    cssClasses: Array.from(el.classList).slice(0, 20).map((c) => c.slice(0, 100)),
    attributes: attributes(el),
    accessibility: accessibility(el),
    nearbyText: nearbyText(el),
    reactComponents: reactComponents(el),
  };
}
