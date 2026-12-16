// useAuth().isLoaded gates sign-in screens. It must stay false until the
// server says who the stored token belongs to, and during server rendering,
// so a signed-in person never sees the sign-in form flash first.

import { afterEach, expect, test } from "bun:test";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { renderToString } from "react-dom/server";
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

function useHarness(userId: string | null) {
	env = createTestEnv({ transport: "poll" });
	if (userId) env.signIn({ userId });
	init({
		baseUrl: "http://test.invalid",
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
