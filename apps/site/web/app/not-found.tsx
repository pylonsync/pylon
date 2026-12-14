import type { NotFoundProps } from "@pylonsync/react";
import { NotFoundView } from "@pylon-site/ui/components/not-found-view";

// app/not-found.tsx → rendered at HTTP 404 for any unmatched URL.
//
// A markdown request for a missing page also gets this page (the runtime
// converts it and answers 404 with text/markdown), so an agent that guesses a
// wrong URL gets the list of pages that exist.
export default function NotFound(_props: NotFoundProps) {
	return <NotFoundView />;
}
