import { type Metadata, type PageProps } from "@pylonsync/react";
import { NotePane } from "../../notes-client";

// A move to a note renders in the browser with no page request, also with
// no connection: a note made offline opens at once.
export const navigation = "client";

export const metadata: Metadata = {
  title: "Note · __APP_NAME__",
  // Notes are private. Keep their URLs out of search results.
  robots: "noindex",
};

// `/notes/[id]`: the note in the editor pane. The notes are private, so the
// server renders the frame and the browser loads the note from the live
// query.
export default function NotePage({ params }: PageProps<{ id: string }>) {
  return <NotePane id={params.id} />;
}
