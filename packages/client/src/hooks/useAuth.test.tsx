// useAuth().isLoaded gates sign-in screens. It must stay false until the
// server says who the stored token belongs to, so a signed-in person never
// sees the sign-in form flash first. A page the server rendered for a
// signed-in user is the exception: it carries the session the server read
// from the cookie, and renders signed in from the first paint.

import { afterEach, expect, test } from "bun:test";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { createContext, createElement, type ReactNode } from "react";
import { renderToString } from "react-dom/server";
import { withServerSession } from "../../../functions/src/ssr-page-tree";
import { db, init } from "@pylonsync/react";
import { createTestEnv, type TestEnv } from "@pylonsync/sync/src/test-harness";

import { useAuth } from "./useAuth";

let env: TestEnv | null = null;
afterEach(async () => {
	cleanup();
	// init() made its own engine; stop it before the harness restores fetch.
	db.sync.stop();
	if (env) {
		await env.dispose();
		env = null;
	}
});

function Gate() {
	const { isLoaded, isSignedIn, userId } = useAuth();
	if (!isLoaded) return <span data-testid="gate">loading</span>;
	return <span data-testid="gate">{isSignedIn ? `app:${userId}` : "sign-in"}</span>;
}

function useHarness(userId: string | null, options: { pageSession?: boolean; token?: string } = {}) {
	env = createTestEnv({ transport: "poll" });
	if (userId) env.signIn({ userId });
	init({
		baseUrl: "http://test.invalid",
		// The harness server stands in for the page's own server.
		pageSession: options.pageSession ?? true,
		...(options.token ? { token: options.token } : {}),
		appName: "harness",
		persist: false,
		multiTab: false,
		transport: "poll",
		storage: (env.engine as unknown as { storage: never }).storage,
	});
}

test("server rendering shows the loading state, not the sign-in form", () => {
	useHarness("u1");
	expect(renderToString(<Gate />)).toContain("loading");
});

test("a signed-in person goes from loading to the app without the sign-in form", async () => {
	useHarness("u1");
	const seen: string[] = [];
	function Recorder() {
		const { isLoaded, isSignedIn } = useAuth();
		seen.push(!isLoaded ? "loading" : isSignedIn ? "app" : "sign-in");
		return <Gate />;
	}
	render(<Recorder />);
	expect(screen.getByTestId("gate").textContent).toBe("loading");
	await act(async () => {
		await db.sync.start();
	});
	await waitFor(() => expect(screen.getByTestId("gate").textContent).toBe("app:u1"));
	expect(seen).not.toContain("sign-in");
});

test("an anonymous visitor gets the sign-in form once the server answers", async () => {
	useHarness(null);
	render(<Gate />);
	expect(screen.getByTestId("gate").textContent).toBe("loading");
	await act(async () => {
		await db.sync.start();
	});
	await waitFor(() => expect(screen.getByTestId("gate").textContent).toBe("sign-in"));
});

/** The tree as the SSR runtime and the client runtime wrap it. */
function signedInPage(session: { userId: string } | null, children: ReactNode) {
	const value = session ? { userId: session.userId, tenantId: null, isAdmin: false, roles: [] } : null;
	return withServerSession(createElement, createContext, value, children);
}

test("a page rendered for a signed-in user renders the app on the server", () => {
	useHarness("u1");
	expect(renderToString(signedInPage({ userId: "u1" }, <Gate />))).toContain("app:u1");
	expect(renderToString(signedInPage(null, <Gate />))).toContain("loading");
});

test("a signed-in reload shows the app from the first paint", async () => {
	useHarness("u1");
	const seen: string[] = [];
	function Recorder() {
		const { isLoaded, isSignedIn } = useAuth();
		seen.push(!isLoaded ? "loading" : isSignedIn ? "app" : "sign-in");
		return <Gate />;
	}
	render(signedInPage({ userId: "u1" }, <Recorder />));
	expect(screen.getByTestId("gate").textContent).toBe("app:u1");
	await act(async () => {
		await db.sync.start();
	});
	await waitFor(() => expect(db.sync.sessionResolved()).toBe(true));
	expect(screen.getByTestId("gate").textContent).toBe("app:u1");
	expect(seen.every((state) => state === "app")).toBe(true);
});

test("the engine's answer replaces the server session", async () => {
	// The cookie said u1, and the stored token belongs to no one.
	useHarness(null);
	render(signedInPage({ userId: "u1" }, <Gate />));
	expect(screen.getByTestId("gate").textContent).toBe("app:u1");
	await act(async () => {
		await db.sync.start();
	});
	await waitFor(() => expect(screen.getByTestId("gate").textContent).toBe("sign-in"));
});

test("an engine with its own server or token does not take the page's session", async () => {
	useHarness("u1", { pageSession: false });
	expect(renderToString(signedInPage({ userId: "u1" }, <Gate />))).toContain("loading");
	db.sync.stop();
	await env!.dispose();
	useHarness("u1", { token: "own-token" });
	expect(renderToString(signedInPage({ userId: "u1" }, <Gate />))).toContain("loading");
});
