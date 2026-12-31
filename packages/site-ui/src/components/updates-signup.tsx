"use client";

import { useState } from "react";
import { callFn } from "@pylonsync/react";

// The footer "updates" form. Visitors are anonymous. The joinUpdates function
// checks the address and removes duplicates on the server, so this form only
// submits and shows the result.
export function UpdatesSignup() {
	const [email, setEmail] = useState("");
	const [state, setState] = useState<"idle" | "busy" | "done">("idle");
	const [error, setError] = useState<string | null>(null);

	async function submit(e: React.FormEvent) {
		e.preventDefault();
		if (state === "busy" || state === "done") return;
		const value = email.trim();
		if (!value) return;
		setState("busy");
		setError(null);
		try {
			await callFn("joinUpdates", { email: value, source: "footer" });
			setState("done");
		} catch (err) {
			setState("idle");
			const { code, message } = err as Error & { code?: string };
			setError(code === "INVALID_EMAIL" ? message : "The signup failed. Try again later.");
		}
	}

	if (state === "done") {
		return <p>You are on the list. We send release notes only.</p>;
	}

	return (
		<form onSubmit={submit}>
			<p>Get release notes by email.</p>
			<label htmlFor="footer-updates-email" className="sr-only">
				Email address
			</label>
			<div className="field mt-3">
				<input
					id="footer-updates-email"
					type="email"
					required
					value={email}
					onChange={(e) => {
						setEmail(e.target.value);
						setError(null);
					}}
					placeholder="you@company.com"
				/>
				<button type="submit" disabled={state === "busy"}>
					{state === "busy" ? "…" : "join"}
				</button>
			</div>
			{error ? (
				<p role="alert" className="mt-2 text-[var(--color-err)]">
					{error}
				</p>
			) : null}
		</form>
	);
}
