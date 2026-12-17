import { type Metadata } from "@pylonsync/react";
import { StartPane } from "./notes-client";

// A move to this page renders in the browser with no page request, also
// with no connection. The notes come from the local replica.
export const navigation = "client";

export const metadata: Metadata = {
  title: "__APP_NAME__",
  description: "Notes that save as you type and sync to each open tab.",
};

// `/`: the list (from the layout) and an empty editor pane. On a phone, only
// the list shows.
export default function IndexPage() {
  return <StartPane />;
}
