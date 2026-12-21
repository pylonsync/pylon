// Instant client navigation, run in the real client runtime: the fixture
// (ssr-client-nav-runtime.fixture.ts) hydrates a page in happy-dom and taps
// through it, in its own process. This checks what it saw:
//
//   - /fast (the page exports navigation = "client") and /offline (an offline
//     route) render with no page fetch;
//   - /slow fetches its page, as before;
//   - back and forward add no history entries and fetch only /slow;
//   - every navigation resets the scroll, like a fetched one, unless it
//     passes scroll: false;
//   - after a deploy, a click moves the page to the new build once instead
//     of a full page load of the old build per click, and an offline page
//     keeps its screen;
//   - a build manifest of another build (an older service worker's cached
//     copy) is not used;
//   - a fetched page rendered for another signed-in user is a full page
//     load, so the sync engine starts again for that user.

import { beforeAll, describe, expect, test } from "bun:test";
import path from "node:path";

let report: Record<string, any> = {};

async function runFixture(mode?: string): Promise<Record<string, any>> {
  const args = [process.execPath, path.join(import.meta.dir, "ssr-client-nav-runtime.fixture.ts")];
  if (mode) args.push(mode);
  const proc = Bun.spawn(args, {
    cwd: path.join(import.meta.dir, ".."),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  await proc.exited;
  const line = out.split("\n").find((l) => l.startsWith("REPORT "));
  if (!line) throw new Error(`fixture printed no report:\n${out}\n${err}`);
  return JSON.parse(line.slice("REPORT ".length));
}

beforeAll(async () => {
  const [main, stale, restore, review, userChange] = await Promise.all([
    runFixture(),
    runFixture("stale-manifest"),
    runFixture("scroll-restore"),
    runFixture("scroll-review"),
    runFixture("user-change"),
  ]);
  report = {
    ...main,
    staleManifest: stale.staleManifest,
    scrollRestore: restore.scrollRestore,
    scrollReview: review.scrollReview,
    userChange: userChange.userChange,
  };
}, 60_000);

describe("instant client navigation", () => {
  test("the page hydrated", () => {
    expect(report.hydrated.heading).toBe("home /");
  });

  test("a fetched page's server session replaces the one the page hydrated with", () => {
    expect(report.hydrated.serverUserId).toBe("u1");
    // A client-only navigation has no new session.
    expect(report.fast.serverUserId).toBe("u1");
    // The same user, with another tenant: the page renders.
    expect(report.slow.serverUserId).toBe("u1");
    expect(report.slow.fullLoads).toEqual([]);
  });

  test("a fetched page rendered for another signed-in user is a full page load", () => {
    const { otherUser, signedOut, signedIn } = report.userChange;
    expect(otherUser.fullLoads).toEqual(["http://localhost/slow"]);
    expect(otherUser.heading).toBe("home /");
    // The engine is not told about the other user before the load.
    expect(otherUser.serverUserId).toBe("u1");
    // Signed out: the page renders and the user id clears.
    expect(signedOut.fullLoads).toEqual([]);
    expect(signedOut.heading).toBe("slow /slow");
    expect(signedOut.serverUserId).toBeNull();
    // Signed in from a signed-out page.
    expect(signedIn.fullLoads).toEqual(["http://localhost/slow"]);
    expect(signedIn.serverUserId).toBeNull();
  });

  test("a full load for another user reloads a destination the location already shows", () => {
    const { seededSamePath } = report.userChange;
    expect(seededSamePath.fullLoads).toEqual(["reload:/slow#top"]);
    expect(seededSamePath.serverUserId).toBeNull();
  });

  test("a replace navigation to another user's page replaces the history entry", () => {
    const { replaced } = report.userChange;
    expect(replaced.fullLoads).toEqual(["replace:http://localhost/slow"]);
    expect(replaced.serverUserId).toBeNull();
  });

  test("a push to the page on screen for another user adds the entry before it reloads", () => {
    const { samePathPush, samePathPushAdded } = report.userChange;
    expect(samePathPush.fullLoads).toEqual(["reload:/slow#part"]);
    expect(samePathPushAdded.added).toBe(1);
  });

  test("Back to an entry with a fragment keeps the fragment when the page reloads", () => {
    expect(report.userChange.backToFragment.fullLoads).toEqual(["reload:/slow#part"]);
  });

  test("an explicit replace to the page on screen drops the old fragment", () => {
    expect(report.userChange.replaceDropsFragment.fullLoads).toEqual(["reload:/slow"]);
  });

  test("a seeded navigation loads the requested URL after page code changed the location", () => {
    expect(report.userChange.seededUrlChanged.fullLoads).toEqual(["reload:/slow?item=1"]);
  });

  test("a full load after a jump to an anchor during a seeded navigation keeps the anchor's entry", () => {
    expect(report.userChange.seededAnchorFullLoad.fullLoads).toEqual(["reload:/slow#part"]);
  });

  test("a seeded navigation to a relative URL reloads the URL it requested", () => {
    const seen = report.userChange.seededRelative;
    expect(seen.pageFetches).toEqual(["/docs/slow"]);
    expect(seen.fullLoads).toEqual(["reload:/docs/slow"]);
  });

  test("a relative replace whose location changed while it loaded reloads the URL it resolved to", () => {
    expect(report.userChange.relativeReplaceChanged.fullLoads).toEqual(["replace:http://localhost/slow#part"]);
  });

  test("a navigation that a newer one replaced does not load a page or change history", () => {
    const { staleReplace } = report.userChange;
    expect(staleReplace.fullLoads).toEqual([]);
    expect(staleReplace.pathname).toBe("/fast");
  });

  test('a click on a route with navigation = "client" makes no page fetch', () => {
    const { fast, hydrated } = report;
    expect(fast.heading).toBe("fast /fast");
    expect(fast.pathname).toBe("/fast");
    expect(fast.pageFetches).toEqual([]);
    expect(fast.historyLength).toBe(hydrated.historyLength + 1);
    expect(fast.scrolls).toEqual([0]);
    // The title comes from the page's static metadata.
    expect(fast.title).toBe("Fast");
  });

  test("a click on an offline route makes no page fetch", () => {
    expect(report.offline.heading).toBe("offline /offline");
    expect(report.offline.pageFetches).toEqual([]);
  });

  test("a route that did not opt in still fetches its page", () => {
    const { slow } = report;
    expect(slow.heading).toBe("slow /slow");
    expect(slow.pageFetches).toEqual(["/slow"]);
    expect(slow.pathname).toBe("/slow");
    expect(slow.scrolls).toEqual([0]);
    expect(slow.title).toBe("Slow");
  });

  test("a navigation with scroll: false keeps the scroll position", () => {
    const { keepFast, keepSlow, keepRouter } = report;
    // A client route, a fetched route, and router.push(href, { scroll: false }).
    expect([keepFast.pathname, keepFast.heading]).toEqual(["/fast", "fast /fast"]);
    expect(keepFast.scrolls).toEqual([]);
    expect(keepSlow.pageFetches).toEqual(["/slow?task=1"]);
    expect(keepSlow.scrolls).toEqual([]);
    expect(keepRouter.pathname).toBe("/fast");
    expect(keepRouter.scrolls).toEqual([]);
  });

  test("a change of only the query keeps the position unless scroll: true", () => {
    expect(report.sameQuery.pathname).toBe("/fast");
    expect(report.sameQuery.scrolls).toEqual([]);
    expect(report.forceTop.scrolls).toEqual([0]);
  });

  test("Back restores the position the page had, and Forward the top", () => {
    expect(report.leaveScrolled.pathname).toBe("/slow");
    expect(report.leaveScrolled.scrolls).toEqual([0]);
    expect(report.backScrolled.pathname).toBe("/fast");
    expect(report.backScrolled.scrolls.at(-1)).toBe(500);
    expect(report.forwardTop.pathname).toBe("/slow");
    expect(report.forwardTop.scrolls.at(-1)).toBe(0);
  });

  test("a slow page with a loading placeholder does not erase the position Back returns to", () => {
    const c = report.scrollCases;
    expect(c.slowLoaded).toBe("/slow");
    expect(c.afterSlowBack.pathname).toBe("/fast");
    expect(c.afterSlowBack.scrolls.at(-1)).toBe(500);
  });

  test("Forward to an entry that kept the position finds that position", () => {
    expect(report.scrollCases.keptForward.scrolls.at(-1)).toBe(400);
  });

  test("Back between hash entries restores the earlier entry's position", () => {
    expect(report.scrollCases.hashBack.scrolls.at(-1)).toBe(300);
    // A hash entry is the same page: no fetch, no render.
    expect(report.scrollCases.hashBack.pageFetches).toEqual([]);
    expect(report.scrollCases.hashForwardFetches).toEqual([]);
  });

  test("a slow change of only the query keeps the page and paints no loading placeholder", () => {
    expect(report.scrollCases.queryOnlyPlaceholders).toBe(0);
    expect(report.scrollCases.newPathPlaceholders).toBeGreaterThan(0);
  });

  test("positions survive a full page load", () => {
    expect(report.scrollCases.savedHas300).toBe(true);
    // A back_forward load with a saved position for its entry.
    expect(report.scrollRestore.scrolls).toContain(700);
  });

  test("back and forward re-render without new history entries, fetching only /slow", () => {
    const { slow, back1, back2, forward1, forward2 } = report;
    expect([back1.pathname, back1.heading]).toEqual(["/offline", "offline /offline"]);
    expect([back2.pathname, back2.heading]).toEqual(["/fast", "fast /fast"]);
    expect([forward1.pathname, forward1.heading]).toEqual(["/offline", "offline /offline"]);
    expect([forward2.pathname, forward2.heading]).toEqual(["/slow", "slow /slow"]);
    expect([back1, back2, forward1].flatMap((o) => o.pageFetches)).toEqual([]);
    expect(forward2.pageFetches).toEqual(["/slow"]);
    for (const o of [back1, back2, forward1, forward2]) {
      expect(o.historyLength).toBe(slow.historyLength);
    }
  });

  test("prefetch on sight waits for idle and skips Save-Data; intent fetches at once", () => {
    const { sightBeforeIdle, sightAfterIdle, saveDataSight, intent } = report.prefetch;
    expect(sightBeforeIdle).toBe(0);
    expect(sightAfterIdle).toBeGreaterThan(0);
    expect(saveDataSight).toBe(0);
    expect(intent).toBeGreaterThan(0);
  });

  test("a page prefetch is marked as one, and a click is not", () => {
    // The server refuses to render a marked request when it is busy. A click
    // must never be refused that way.
    const { prefetchHeaders, clickHeaders } = report.prefetch;
    expect(prefetchHeaders).toEqual({ nav: "1", prefetch: "1" });
    expect(clickHeaders).toEqual({ nav: "1", prefetch: null });
  });
});

describe("history and scroll", () => {
  test("Back to a slow page, then Forward before it loads, shows the page the URL names", () => {
    for (const key of ["forwardAfter50", "forwardAfter200"]) {
      const seen = report.scrollReview[key];
      expect([seen.pathname, seen.heading]).toEqual(["/fast", "fast /fast"]);
    }
  });

  test("Back to a slow page on another path paints its loading placeholder", () => {
    expect(report.scrollReview.forwardAfter200.placeholders).toBeGreaterThan(0);
  });

  test("a scroll during a seeded navigation's load is the new page's position", () => {
    // The optimistic paint has no server props yet, so no pathname.
    expect(report.scrollReview.seededPainted).toStartWith("slow");
    expect(report.scrollReview.seededForward).toBe(400);
  });

  test("a document back from the back-forward cache keeps the positions other documents saved", () => {
    expect(report.scrollReview.otherDocumentKept).toBe(true);
  });

  test("a fragment with a bad percent escape still scrolls to its anchor", () => {
    expect(report.scrollReview.badEscape).toEqual({ anchorScrolled: true, errors: [] });
  });

  test("Back to the same page while its loading placeholder shows still loads the page", () => {
    const seen = report.scrollReview.placeholderThenBack;
    expect(seen.placeholderPainted).toBeGreaterThan(0);
    expect([seen.url, seen.heading]).toEqual(["/slow", "slow /slow"]);
    // The navigation that painted the placeholder loads the page, and
    // restores the position of the entry Back selected.
    expect(seen.fetches).toEqual(["/slow"]);
    expect(seen.scroll).toBe(250);
  });

  test("a jump to an anchor while a seeded page loads keeps the load and the fragment", () => {
    expect(report.scrollReview.seededAnchor).toEqual({ url: "/slow#part", heading: "slow /slow" });
  });

  test("Forward before a slow page painted lets the restored page record its scroll", () => {
    expect(report.scrollReview.forwardScroll).toBe(321);
  });

  test("a jump to an anchor stops a navigation without a seed to the same page", () => {
    expect(report.scrollReview.unseededThenAnchor).toEqual({ url: "/slow#part", added: 1 });
  });

  test("an entry that page code added while a seeded page loads keeps its state", () => {
    expect(report.scrollReview.seededState).toEqual({
      url: "/slow#new",
      tabName: "new",
      component: "app/slow/page",
    });
  });

  test("a refresh of a seeded page, then an anchor jump, still loads the page's server data", () => {
    expect(report.scrollReview.seededRefreshAnchor).toEqual({
      url: "/slow#part",
      heading: "slow /slow",
      added: 1,
      // The page stays at the anchor when its data arrives.
      scrollY: 600,
      // Back and Forward between the page's entries keep the one load.
      fetches: [],
    });
  });

  test("an anchor jump before a seeded push paints over a placeholder keeps the anchor's entry", () => {
    const seen = report.scrollReview.placeholderSeededPushAnchor;
    expect(seen.placeholderShown).toBeGreaterThan(0);
    expect([seen.url, seen.heading, seen.added]).toEqual(["/slow#new", "slow /slow", 0]);
  });

  test("a URL that does not parse leaves scroll positions recording", () => {
    expect(report.scrollReview.badUrl).toEqual({ threw: true, recorded: 777 });
  });
});

describe("a deploy while the page is open", () => {
  const early = (url: string) => ({ url, skipIfPendingWrites: true });
  const recheck = (url: string) => ({ url, recheck: true });

  test("before the deploy, an entry that fails to load still gets one full page load", () => {
    const { sameBuildFailure } = report.deploy;
    expect(sameBuildFailure.moves).toEqual([early("/reports"), recheck("/reports")]);
    expect(sameBuildFailure.fullLoads).toEqual(["http://localhost/reports"]);
  });

  test("a page route served by the new build moves the page once, with no full load", () => {
    const { pageRoute } = report.deploy;
    expect(pageRoute.pageFetches).toEqual(["/reports"]);
    expect(pageRoute.moves).toEqual([early("/reports"), recheck("/reports")]);
    expect(pageRoute.fullLoads).toEqual([]);
  });

  test("a client route whose entry the deploy removed moves the page, with no page fetch", () => {
    const { clientRoute } = report.deploy;
    expect(clientRoute.moves).toEqual([early("/quick"), recheck("/quick")]);
    expect(clientRoute.pageFetches).toEqual([]);
    expect(clientRoute.fullLoads).toEqual([]);
  });

  test("when the last check saw the new build, the click moves at once", () => {
    const { knownAhead } = report.deploy;
    expect(knownAhead.moves).toEqual([early("/reports")]);
    expect(knownAhead.pageFetches).toEqual([]);
    expect(knownAhead.fullLoads).toEqual([]);
  });

  test("offline, a route that cannot load keeps the current screen", () => {
    const { offline } = report.deploy;
    expect(offline.fullLoads).toEqual([]);
    expect(offline.heading).toBe("slow /slow");
  });

  test("a page that already moved and is still on the old build gets one full load, not a loop", () => {
    const { blocked } = report.deploy;
    expect(blocked.moves).toEqual([early("/reports"), recheck("/reports")]);
    expect(blocked.fullLoads).toEqual(["http://localhost/reports"]);
  });

  test("another build's manifest is not used: no route files of that build load", () => {
    const stale = report.staleManifest;
    expect(stale.warnedAboutManifest).toBe(true);
    expect(stale.preloads.filter((h: string) => h.includes("-v0"))).toEqual([]);
    expect(stale.moves).toEqual([early("/reports"), recheck("/reports")]);
    expect(stale.fullLoads).toEqual([]);
  });
});
