import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";
import { useRouter } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { openTaskHref, useOpenTask } from "../lib/use-open-task";
import * as projectPage from "../app/projects/[id]/page";

// A browser history the test can read. Each entry keeps its own state, as a
// browser does. `useRouter` calls `window.__pylon.navigate`, which writes a
// fresh state on push and replace, as the runtime does.
interface Entry {
  url: string;
  state: Record<string, unknown> | null;
}
let entries: Entry[] = [];
let index = 0;
const history = window.history;
const real = { back: history.back, forward: history.forward, replaceState: history.replaceState };
const happyDOM = (window as unknown as { happyDOM: { setURL(url: string): void } }).happyDOM;

// Put `href` in the address bar and tell the router hooks.
function show(href: string, event: string) {
  happyDOM.setURL(`http://localhost${href}`);
  window.dispatchEvent(new Event(event));
}

function go(delta: number) {
  index = Math.min(entries.length - 1, Math.max(0, index + delta));
  show(entries[index]!.url, "popstate");
}

/** The entries up to the current one: what Back walks through. */
const behind = () => entries.slice(0, index + 1).map((e) => e.url);

beforeEach(() => {
  entries = [{ url: "/projects/p1", state: null }];
  index = 0;
  show("/projects/p1", "popstate");
  (window as unknown as { __pylon: unknown }).__pylon = {
    navigate: async (href: string, opts: { push?: boolean; replace?: boolean }) => {
      const entry = { url: href, state: { key: href } };
      if (opts.replace) entries[index] = entry;
      else {
        entries = [...entries.slice(0, index + 1), entry];
        index += 1;
      }
      show(href, "pylon:navigation");
    },
  };
  Object.defineProperty(history, "state", { configurable: true, get: () => entries[index]!.state });
  history.replaceState = (state: Record<string, unknown> | null) => {
    entries[index] = { ...entries[index]!, state };
  };
  history.back = () => go(-1);
  history.forward = () => go(1);
});

afterEach(() => {
  cleanup();
  delete (history as unknown as { state?: unknown }).state;
  Object.assign(history, real);
  delete (window as unknown as { __pylon?: unknown }).__pylon;
});

function Board() {
  const task = useOpenTask("p1");
  const router = useRouter();
  return (
    <>
      <p>open: {task.openTaskId ?? "none"}</p>
      <Button onClick={() => task.open("t1")}>Open t1</Button>
      <Button onClick={() => task.open("t2")}>Open t2</Button>
      <Button onClick={() => openTaskHref(router, "/projects/p1?task=t3")}>Palette t3</Button>
      <Button onClick={task.close}>Close</Button>
    </>
  );
}

const click = (name: string) =>
  act(async () => {
    screen.getByRole("button", { name }).click();
  });

describe("useOpenTask", () => {
  test("closing a task opened from the board returns to the board entry", async () => {
    render(<Board />);
    await click("Open t1");
    expect(screen.getByText("open: t1")).toBeDefined();
    await click("Close");
    expect(screen.getByText("open: none")).toBeDefined();
    // Back from here leaves the page; it does not open the task again.
    expect(behind()).toEqual(["/projects/p1"]);
  });

  test("repeated open and close adds no history entries", async () => {
    render(<Board />);
    for (let round = 0; round < 3; round++) {
      await click("Open t1");
      await click("Close");
    }
    expect(behind()).toEqual(["/projects/p1"]);
  });

  test("opening another task replaces the open one", async () => {
    render(<Board />);
    await click("Open t1");
    await click("Open t2");
    expect(entries.map((e) => e.url)).toEqual(["/projects/p1", "/projects/p1?task=t2"]);
    await click("Close");
    expect(behind()).toEqual(["/projects/p1"]);
  });

  test("closing a task that a link opened replaces it with the board", async () => {
    entries = [
      { url: "/", state: null },
      { url: "/projects/p1?task=t1", state: null },
    ];
    index = 1;
    show("/projects/p1?task=t1", "popstate");
    render(<Board />);
    expect(screen.getByText("open: t1")).toBeDefined();
    await click("Close");
    expect(entries.map((e) => e.url)).toEqual(["/", "/projects/p1"]);
    expect(index).toBe(1);
  });

  test("a task picked in ⌘K while another is open replaces it, and closing returns to the board", async () => {
    render(<Board />);
    await click("Open t1");
    await click("Palette t3");
    expect(entries.map((e) => e.url)).toEqual(["/projects/p1", "/projects/p1?task=t3"]);
    await click("Close");
    expect(screen.getByText("open: none")).toBeDefined();
    expect(behind()).toEqual(["/projects/p1"]);
  });

  test("a task opened from the board with a trailing slash returns to the board entry", async () => {
    entries = [{ url: "/projects/p1/", state: null }];
    show("/projects/p1/", "popstate");
    render(<Board />);
    await click("Open t1");
    await click("Close");
    expect(behind()).toEqual(["/projects/p1/"]);
  });

  test("an empty task parameter counts as a closed sheet", async () => {
    entries = [
      { url: "/", state: null },
      { url: "/projects/p1?task=", state: null },
    ];
    index = 1;
    show("/projects/p1?task=", "popstate");
    render(<Board />);
    expect(screen.getByText("open: none")).toBeDefined();
    await click("Open t1");
    // The board entry stays, so Back closes the sheet.
    expect(entries.map((e) => e.url)).toEqual(["/", "/projects/p1?task=", "/projects/p1?task=t1"]);
  });

  test("a task open that another navigation cancels does not mark a later entry", async () => {
    // An older entry for t1 with no mark, behind the board.
    entries = [
      { url: "/projects/p1?task=t1", state: null },
      { url: "/projects/p1", state: null },
    ];
    index = 1;
    show("/projects/p1", "popstate");
    // The open never lands: another navigation goes first.
    const navigate = (window as unknown as { __pylon: { navigate: Function } }).__pylon.navigate;
    (window as unknown as { __pylon: { navigate: Function } }).__pylon.navigate = async () => {};
    render(<Board />);
    await click("Open t1");
    (window as unknown as { __pylon: { navigate: Function } }).__pylon.navigate = navigate;
    // Back shows the older t1 entry, and the runtime announces it.
    await act(async () => {
      history.back();
      window.dispatchEvent(new Event("pylon:navigation"));
    });
    expect(screen.getByText("open: t1")).toBeDefined();
    expect(entries[0]!.state).toBeNull();
  });

  test("a task entry keeps its origin through Back and Forward", async () => {
    render(<Board />);
    await click("Open t1");
    await act(async () => history.back());
    expect(screen.getByText("open: none")).toBeDefined();
    await act(async () => history.forward());
    expect(screen.getByText("open: t1")).toBeDefined();
    await click("Close");
    // Close went back to the board entry instead of adding a second one.
    expect(behind()).toEqual(["/projects/p1"]);
    expect(entries.map((e) => e.url)).toEqual(["/projects/p1", "/projects/p1?task=t1"]);
  });
});

test("the project page renders in the browser, so a task opens with no page request", () => {
  expect(projectPage.navigation).toBe("client");
});
