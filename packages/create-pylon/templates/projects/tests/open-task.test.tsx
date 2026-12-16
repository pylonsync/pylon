import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { act, cleanup, render, screen } from "@testing-library/react";
import { Button } from "@/components/ui/button";
import { useOpenTask } from "../lib/use-open-task";
import * as projectPage from "../app/projects/[id]/page";

// A browser history the test can read. `useRouter` calls
// `window.__pylon.navigate`, and `back` pops one entry, as the runtime does.
let entries: string[] = [];
let index = 0;
const realBack = window.history.back;
const happyDOM = (window as unknown as { happyDOM: { setURL(url: string): void } }).happyDOM;

// Put `href` in the address bar and tell the router hooks.
function show(href: string, event: string) {
  happyDOM.setURL(`http://localhost${href}`);
  window.dispatchEvent(new Event(event));
}

beforeEach(() => {
  entries = ["/projects/p1"];
  index = 0;
  show("/projects/p1", "popstate");
  (window as unknown as { __pylon: unknown }).__pylon = {
    navigate: async (href: string, opts: { push?: boolean; replace?: boolean }) => {
      if (opts.replace) entries[index] = href;
      else {
        entries = [...entries.slice(0, index + 1), href];
        index += 1;
      }
      show(href, "pylon:navigation");
    },
  };
  window.history.back = () => {
    index = Math.max(0, index - 1);
    show(entries[index]!, "popstate");
  };
});

afterEach(() => {
  cleanup();
  window.history.back = realBack;
  delete (window as unknown as { __pylon?: unknown }).__pylon;
});

function Board() {
  const task = useOpenTask("p1");
  return (
    <>
      <p>open: {task.openTaskId ?? "none"}</p>
      <Button onClick={() => task.open("t1")}>Open t1</Button>
      <Button onClick={() => task.open("t2")}>Open t2</Button>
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
    expect(entries.slice(0, index + 1)).toEqual(["/projects/p1"]);
  });

  test("repeated open and close adds no history entries", async () => {
    render(<Board />);
    for (let round = 0; round < 3; round++) {
      await click("Open t1");
      await click("Close");
    }
    expect(entries.slice(0, index + 1)).toEqual(["/projects/p1"]);
  });

  test("opening another task replaces the open one", async () => {
    render(<Board />);
    await click("Open t1");
    await click("Open t2");
    expect(entries).toEqual(["/projects/p1", "/projects/p1?task=t2"]);
    await click("Close");
    expect(entries.slice(0, index + 1)).toEqual(["/projects/p1"]);
  });

  test("closing a task that a link opened replaces it with the board", async () => {
    entries = ["/", "/projects/p1?task=t1"];
    index = 1;
    show("/projects/p1?task=t1", "popstate");
    render(<Board />);
    expect(screen.getByText("open: t1")).toBeDefined();
    await click("Close");
    expect(entries).toEqual(["/", "/projects/p1"]);
    expect(index).toBe(1);
  });
});

test("the project page renders in the browser, so a task opens with no page request", () => {
  expect(projectPage.navigation).toBe("client");
});
