"use client";

import { useEffect } from "react";
import { Link } from "@pylonsync/react";
import { MarketingShell } from "@pylon-site/ui/components/marketing-shell";
import { PageHead } from "@pylon-site/ui/components/sheet";

// Root error boundary. It catches an error that a page throws while it
// renders and shows it inside the normal page frame.
export default function RootError({
	error,
	reset,
}: {
	error: Error & { digest?: string };
	reset: () => void;
}) {
	useEffect(() => {
		console.error("[root/error]", error.digest, error);
	}, [error]);

	const isUnreachable =
		error.name === "PylonUnreachableError" ||
		/timed out|unreachable|fetch failed/i.test(error.message);

	return (
		<MarketingShell>
			<PageHead
				crumbs={[{ label: "Error" }]}
				title={isUnreachable ? "pylonsync.com is restarting" : "Something went wrong"}
				lede={
					isUnreachable
						? "The server did not respond in time. This usually means that a deploy just finished. Try again in a few seconds."
						: error.message || "An unexpected error occurred."
				}
			>
				<div className="hero-links">
					<button type="button" className="primary" onClick={reset}>
						try again
					</button>
					<Link href="/">home</Link>
				</div>
				{error.digest ? <p className="lede-more">{error.digest}</p> : null}
			</PageHead>
		</MarketingShell>
	);
}
