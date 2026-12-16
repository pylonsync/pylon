// The dashboard and the browse list with a fake `@pylonsync/react`: the test
// sets the live rows and answers each server call.
import { afterEach, beforeEach, describe, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { SubmissionRow } from "../lib/directory";
import { Button } from "../components/ui/button";

type Call = { name: string; args: Record<string, unknown> };
const live: Record<string, Record<string, unknown>[]> = { Listing: [], QueueSignal: [] };
const listeners = new Set<() => void>();
const calls: Call[] = [];
const searches: Record<string, unknown>[] = [];
let answer: (call: Call) => Promise<unknown> = async () => null;
// The search server: the facet counts for a spec. The test can hold its answers.
type SearchAnswer = { facetCounts: Record<string, Record<string, number>>; total: number };
let searchAnswer = (spec: Record<string, unknown>): SearchAnswer =>
  JSON.stringify(spec.filters) === JSON.stringify({ category: "Design" })
    ? { facetCounts: { category: { Design: 2 } }, total: 2 }
    : { facetCounts: { category: { Design: 2, Code: 3 } }, total: 5 };
let searchGate: Promise<void> = Promise.resolve();
const EMPTY_SEARCH = { hits: [], facetCounts: {}, total: 0, tookMs: 0, error: null, refresh: async () => {} };

mock.module("@pylonsync/react", () => {
  const React = require("react") as typeof import("react");
  return {
    db: {
      useQuery: (entity: string) => {
        const [, rerender] = React.useState(0);
        React.useEffect(() => {
          const listener = () => rerender((n) => n + 1);
          listeners.add(listener);
          return () => void listeners.delete(listener);
        }, []);
        return { data: live[entity] ?? [], loading: false, error: null };
      },
      // As the real hook: results live in state, so they are stable between
      // renders. After the spec changes, the previous results show, with
      // `loading` false, until the effect starts the new request.
      useSearch: (_entity: string, spec: Record<string, unknown>) => {
        searches.push(spec);
        const key = JSON.stringify(spec);
        const [result, setResult] = React.useState({ ...EMPTY_SEARCH, loading: true });
        React.useEffect(() => {
          let live = true;
          setResult((last) => (last.loading ? last : { ...last, loading: true }));
          void searchGate.then(() => {
            if (live) setResult({ ...EMPTY_SEARCH, ...searchAnswer(JSON.parse(key)), loading: false });
          });
          return () => {
            live = false;
          };
        }, [key]);
        return result;
      },
    },
    Link: ({ href, children, ...rest }: { href: string; children?: unknown }) =>
      React.createElement("a", { href, ...rest }, children as never),
    callFn: (name: string, args: Record<string, unknown> = {}) => {
      const call = { name, args };
      calls.push(call);
      return answer(call);
    },
  };
});
mock.module("@pylonsync/client", () => ({
  useAuth: () => ({ signOut: async () => {} }),
  EnsureGuest: ({ children }: { children: unknown }) => children,
}));

const { DirectoryDashboard } = await import("../app/dashboard/dashboard-client");
const { BrowseInner } = await import("../app/(marketing)/directory-browse");
const { useLocalVotes } = await import("../components/directory/use-local-votes");

const sub = (id: string, name: string, status = "new"): SubmissionRow => ({
  id,
  submitterName: "Ada",
  submitterEmail: "ada@example.com",
  name,
  tagline: `${name} tagline`,
  url: `https://${id}.example.com`,
  category: "Design",
  status,
  createdAt: new Date().toISOString(),
});

function setLive(entity: string, rows: Record<string, unknown>[]) {
  live[entity] = rows;
  act(() => listeners.forEach((listener) => listener()));
}

const httpError = (code: string, message: string) => Object.assign(new Error(message), { code });
const named = (name: string) => calls.filter((c) => c.name === name);

beforeEach(() => {
  searchGate = Promise.resolve();
  live.Listing = [];
  live.QueueSignal = [];
  calls.length = 0;
  searches.length = 0;
  localStorage.clear();
});
afterEach(cleanup);

describe("the review queue", () => {
  test("a non-owner does not call seedDemo", async () => {
    answer = async (call) => (call.name === "submissionsForOwner" ? { authorized: false } : null);
    render(<DirectoryDashboard userEmail="guest@example.com" />);
    await screen.findByText(/Only the/);
    expect(named("seedDemo")).toHaveLength(0);
  });

  test("loads again when another tab rejects a submission", async () => {
    let queue = [sub("a", "Alpha")];
    answer = async (call) => (call.name === "submissionsForOwner" ? { authorized: true, submissions: queue } : null);
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    await screen.findByRole("button", { name: "Alpha" });
    const before = named("submissionsForOwner").length;
    // Another tab rejects Alpha: no listing changes, the queue signal does.
    queue = [sub("a", "Alpha", "rejected")];
    setLive("QueueSignal", [{ id: "q", version: 2 }]);
    await waitFor(() => expect(named("submissionsForOwner").length).toBeGreaterThan(before));
  });

  test("a CONFLICT loads the queue again", async () => {
    let queue = [sub("a", "Alpha")];
    answer = async (call) => {
      if (call.name === "submissionsForOwner") return { authorized: true, submissions: queue };
      if (call.name === "rejectSubmission") {
        queue = [sub("a", "Alpha", "approved")];
        throw httpError("CONFLICT", "This submission is approved. Its listing is in the directory.");
      }
      return null;
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "Alpha" }));
    const sheet = await screen.findByRole("dialog");
    fireEvent.click(within(sheet).getByRole("button", { name: "Reject" }));
    const confirm = await screen.findByRole("alertdialog");
    const before = named("submissionsForOwner").length;
    fireEvent.click(within(confirm).getByRole("button", { name: "Reject" }));
    await waitFor(() => expect(named("submissionsForOwner").length).toBeGreaterThan(before));
    // Alpha is approved now, so the reject dialog closes.
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  });

  test("a load that resumes after seeding does not replace a newer queue", async () => {
    let finishSeed: (value: { seeded: boolean }) => void = () => {};
    let queue: SubmissionRow[] = [];
    answer = (call) => {
      if (call.name === "submissionsForOwner") return Promise.resolve({ authorized: true, submissions: queue });
      if (call.name === "seedDemo") return new Promise((resolve) => (finishSeed = resolve));
      return Promise.resolve(null);
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    await waitFor(() => expect(named("seedDemo")).toHaveLength(1));
    // A submission arrives while seedDemo runs.
    queue = [sub("b", "Beta")];
    setLive("QueueSignal", [{ id: "q", version: 2 }]);
    await screen.findByRole("button", { name: "Beta" });
    await act(async () => finishSeed({ seeded: false }));
    expect(screen.getByRole("button", { name: "Beta" })).toBeTruthy();
  });

  test("a decided row stays disabled until the queue shows its new status", async () => {
    let queue = [sub("a", "Alpha")];
    let finishRefresh = () => {};
    let holdRefresh = false;
    answer = (call) => {
      if (call.name === "submissionsForOwner") {
        const snapshot = { authorized: true, submissions: queue };
        return holdRefresh
          ? new Promise((resolve) => (finishRefresh = () => resolve(snapshot)))
          : Promise.resolve(snapshot);
      }
      if (call.name === "approveSubmission") {
        queue = [sub("a", "Alpha", "approved")];
        holdRefresh = true;
        return Promise.resolve(null);
      }
      return Promise.resolve(null);
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    await screen.findByRole("button", { name: "Alpha" });
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(named("approveSubmission")).toHaveLength(1));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    // The approval is done, the refresh is not. The row still shows "new".
    expect(screen.getByRole("button", { name: "Approve" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Actions for Alpha" }).hasAttribute("disabled")).toBe(true);
    await act(async () => finishRefresh());
    await waitFor(() => expect(screen.queryByRole("button", { name: "Approve" })).toBeNull());
  });

  test("a finished approval closes only the sheet it started from", async () => {
    let finishApprove = () => {};
    answer = (call) => {
      if (call.name === "submissionsForOwner") {
        return Promise.resolve({ authorized: true, submissions: [sub("a", "Alpha"), sub("b", "Beta")] });
      }
      if (call.name === "approveSubmission") return new Promise<void>((resolve) => (finishApprove = resolve));
      return Promise.resolve(null);
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "Alpha" }));
    const sheetA = await screen.findByRole("dialog");
    fireEvent.click(within(sheetA).getByRole("button", { name: "Approve and publish" }));
    await waitFor(() => expect(named("approveSubmission")).toHaveLength(1));
    // The curator opens Beta while Alpha's approval runs.
    fireEvent.keyDown(sheetA, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Beta" }));
    await screen.findByRole("heading", { name: "Beta" });
    await act(async () => finishApprove());
    await waitFor(() => expect(named("submissionsForOwner").length).toBeGreaterThan(1));
    expect(screen.getByRole("heading", { name: "Beta" })).toBeTruthy();
  });
});

describe("the browse list", () => {
  test("with every category shown, one search runs", async () => {
    answer = async () => null;
    render(<BrowseInner />);
    await waitFor(() => expect(searches.length).toBeGreaterThan(0));
    const specs = new Set(searches.map((spec) => JSON.stringify(spec)));
    expect(specs.size).toBe(1);
  });

  test("a switch back to All keeps every tab until the full counts arrive", async () => {
    answer = async () => null;
    render(<BrowseInner />);
    fireEvent.click(await screen.findByRole("tab", { name: /Design/ }));
    await waitFor(() => expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy());
    // Hold the next search answers. The All search still holds Design's results.
    let release = () => {};
    searchGate = new Promise<void>((resolve) => (release = resolve));
    fireEvent.click(screen.getByRole("tab", { name: /All/ }));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /All/ }).textContent).toContain("5");
    await act(async () => release());
    expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy();
  });

  test("with a category chosen, a second search gives every tab's count", async () => {
    answer = async () => null;
    render(<BrowseInner />);
    fireEvent.click(await screen.findByRole("tab", { name: /Design/ }));
    await waitFor(() =>
      expect(searches.some((spec) => JSON.stringify(spec.filters) === "{}" && spec.pageSize === 1)).toBe(true),
    );
  });
});

describe("local votes", () => {
  function Votes({ send }: { send: (id: string) => Promise<unknown> }) {
    const votes = useLocalVotes(send);
    return (
      <Button aria-pressed={votes.has("x")} onClick={() => void votes.vote("x")}>
        vote
      </Button>
    );
  }

  test("a vote in another tab shows here", async () => {
    render(<Votes send={async () => null} />);
    expect(screen.getByRole("button").getAttribute("aria-pressed")).toBe("false");
    localStorage.setItem("voted:x", "1");
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "voted:x", newValue: "1" }));
    });
    await waitFor(() => expect(screen.getByRole("button").getAttribute("aria-pressed")).toBe("true"));
  });

  test("a vote that another tab cast first is not sent again", async () => {
    const send = mock(async () => null);
    render(<Votes send={send} />);
    localStorage.setItem("voted:x", "1");
    fireEvent.click(screen.getByRole("button"));
    await waitFor(() => expect(screen.getByRole("button").getAttribute("aria-pressed")).toBe("true"));
    expect(send).not.toHaveBeenCalled();
  });
});
