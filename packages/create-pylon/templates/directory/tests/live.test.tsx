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
const defaultSearchAnswer = (spec: Record<string, unknown>): SearchAnswer =>
  JSON.stringify(spec.filters) === JSON.stringify({ category: "Design" })
    ? { facetCounts: { category: { Design: 2 } }, total: 2 }
    : { facetCounts: { category: { Design: 2, Code: 3 } }, total: 5 };
// Throw to fail the search.
let searchAnswer = defaultSearchAnswer;
let searchGate: Promise<void> = Promise.resolve();
// Each mounted search runs again when the test calls these, as a live
// refresh does.
const searchRefreshers = new Set<() => void>();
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
      // `loading` false, until the effect starts the new request. A request
      // clears the last error and keeps the last results. A failed request
      // keeps them too.
      useSearch: (_entity: string, spec: Record<string, unknown>) => {
        searches.push(spec);
        const key = JSON.stringify(spec);
        const [result, setResult] = React.useState<Record<string, unknown>>({ ...EMPTY_SEARCH, loading: true });
        const [refreshes, setRefreshes] = React.useState(0);
        React.useEffect(() => {
          const refresh = () => setRefreshes((n) => n + 1);
          searchRefreshers.add(refresh);
          return () => void searchRefreshers.delete(refresh);
        }, []);
        React.useEffect(() => {
          let live = true;
          setResult((last) => (last.loading && !last.error ? last : { ...last, loading: true, error: null }));
          void searchGate.then(() => {
            if (!live) return;
            try {
              setResult({ ...EMPTY_SEARCH, ...searchAnswer(JSON.parse(key)), loading: false });
            } catch (error) {
              setResult((last) => ({ ...last, loading: false, error }));
            }
          });
          return () => {
            live = false;
          };
        }, [key, refreshes]);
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
  searchAnswer = defaultSearchAnswer;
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

  test("a decided row stays disabled until its own refresh ends, while other rows are decided", async () => {
    const queue = [sub("a", "Alpha"), sub("b", "Beta")];
    let holdRefresh = false;
    answer = (call) => {
      if (call.name === "submissionsForOwner") {
        return holdRefresh ? new Promise(() => {}) : Promise.resolve({ authorized: true, submissions: queue });
      }
      if (call.name === "approveSubmission") {
        holdRefresh = true;
        return call.args.submissionId === "a" ? Promise.reject(new Error("offline")) : Promise.resolve(null);
      }
      return Promise.resolve(null);
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    await screen.findByRole("button", { name: "Alpha" });
    const approveFor = (name: string) =>
      within(screen.getByRole("button", { name }).closest("li")!).getByRole("button", { name: "Approve" });
    // Alpha's approval fails. Its refresh does not finish.
    fireEvent.click(approveFor("Alpha"));
    await waitFor(() => expect(named("approveSubmission")).toHaveLength(1));
    // The curator approves Beta meanwhile.
    fireEvent.click(approveFor("Beta"));
    await waitFor(() => expect(named("approveSubmission")).toHaveLength(2));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    // Alpha is still waiting for its refresh, so it cannot be decided again.
    expect(approveFor("Alpha").hasAttribute("disabled")).toBe(true);
    expect(approveFor("Beta").hasAttribute("disabled")).toBe(true);
  });

  test("a rejection is done when the newest load ends, even if an older load stalls", async () => {
    let queue = [sub("a", "Alpha")];
    let stallNext = false;
    answer = (call) => {
      if (call.name === "submissionsForOwner") {
        if (stallNext) {
          stallNext = false;
          return new Promise(() => {});
        }
        return Promise.resolve({ authorized: true, submissions: queue });
      }
      if (call.name === "rejectSubmission") {
        stallNext = true;
        return Promise.reject(new Error("offline"));
      }
      return Promise.resolve(null);
    };
    render(<DirectoryDashboard userEmail="owner@example.com" />);
    fireEvent.click(await screen.findByRole("button", { name: "Alpha" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Reject" }));
    const confirm = await screen.findByRole("alertdialog");
    const before = named("submissionsForOwner").length;
    fireEvent.click(within(confirm).getByRole("button", { name: "Reject" }));
    // The refresh after the failed rejection stalls.
    await waitFor(() => expect(named("submissionsForOwner").length).toBe(before + 1));
    expect(within(confirm).getByRole("button", { name: "Cancel" }).hasAttribute("disabled")).toBe(true);
    // Another tab changes the queue. That load finishes.
    queue = [sub("a", "Alpha")];
    setLive("QueueSignal", [{ id: "q", version: 3 }]);
    await waitFor(() => expect(named("submissionsForOwner").length).toBe(before + 2));
    await waitFor(() =>
      expect(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Cancel" }).hasAttribute("disabled")).toBe(false),
    );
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

  test("a failed search and its live retry do not take the counts from another category", async () => {
    answer = async () => null;
    render(<BrowseInner />);
    fireEvent.click(await screen.findByRole("tab", { name: /Design/ }));
    await waitFor(() => expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy());
    // The All search fails once.
    let failAll = true;
    searchAnswer = (spec) => {
      if (failAll && spec.pageSize === 100 && JSON.stringify(spec.filters) === "{}") throw new Error("offline");
      return defaultSearchAnswer(spec);
    };
    fireEvent.click(screen.getByRole("tab", { name: /All/ }));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy();
    // A live refresh retries. Hold its answer: the hook still holds Design's results.
    failAll = false;
    let release = () => {};
    searchGate = new Promise<void>((resolve) => (release = resolve));
    act(() => searchRefreshers.forEach((refresh) => refresh()));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    expect(screen.getByRole("tab", { name: /Code/ })).toBeTruthy();
    await act(async () => release());
    await waitFor(() => expect(screen.getByRole("tab", { name: /All/ }).textContent).toContain("5"));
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
