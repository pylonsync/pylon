import { expect, test } from "bun:test";
import { oauthStartUrl } from "../src/lib/api";

test("the OAuth buttons navigate to Pylon's own start endpoint", () => {
	const url = new URL(
		oauthStartUrl("google", "https://app.example/login?next=/a&b=1"),
		"https://app.example",
	);
	expect(url.pathname.endsWith("/api/auth/login/google")).toBe(true);
	expect(url.searchParams.get("redirect")).toBe("1");
	expect(url.searchParams.get("callback")).toBe("https://app.example/login?next=/a&b=1");
});
