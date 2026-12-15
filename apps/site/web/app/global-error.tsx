"use client";

// Last-resort error boundary: catches errors thrown inside the root
// layout itself (where error.tsx can't reach, because error.tsx is a
// CHILD of the layout it's protecting). Next requires this file to
// render its own <html> + <body> since the root layout is gone.
//
// In practice this fires almost never. The bare HTML prevents a blank page.
// The globals.css stylesheet is not available here, so the colors and the
// font are inline and match the dark theme.
export default function GlobalError({
	error,
	reset,
}: {
	error: Error & { digest?: string };
	reset: () => void;
}) {
	return (
		<html lang="en">
			<body
				style={{
					margin: 0,
					minHeight: "100vh",
					display: "flex",
					alignItems: "center",
					justifyContent: "center",
					fontFamily: "ui-monospace, 'SF Mono', Menlo, Consolas, monospace",
					background: "#0a0a0a",
					color: "#f2f2f2",
				}}
			>
				<div style={{ maxWidth: 420, padding: "0 1.5rem", textAlign: "center" }}>
					<h1 style={{ fontSize: 16, fontWeight: 500, margin: 0, letterSpacing: "0.08em", textTransform: "uppercase" }}>
						Something went wrong
					</h1>
					<p
						style={{
							fontSize: 13,
							color: "#9a9a9a",
							marginTop: 8,
							marginBottom: 16,
						}}
					>
						{error.message || "An unexpected error occurred."}
					</p>
					<button
						type="button"
						onClick={reset}
						style={{
							background: "transparent",
							color: "#9b7dff",
							border: 0,
							padding: 0,
							font: "inherit",
							fontSize: 13,
							cursor: "pointer",
						}}
					>
						try again
					</button>
					{error.digest && (
						<div
							style={{
								marginTop: 16,
								fontSize: 11,
								fontFamily: "ui-monospace, monospace",
								color: "#6e6e6e",
							}}
						>
							{error.digest}
						</div>
					)}
				</div>
			</body>
		</html>
	);
}
