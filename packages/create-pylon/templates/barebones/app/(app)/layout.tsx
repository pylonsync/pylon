import type { ReactNode } from "react";
import type { PageProps } from "@pylonsync/react";
import { Toaster } from "@/components/ui/toast";
import { NotesApp } from "./notes-client";

// The layout for `/` and `/notes/[id]`. `(app)` is a route group, so it does
// not show in the URL. The layout stays mounted when the route changes, so
// the list keeps its search and scroll position. The open note comes from
// the route params.
export default function AppLayout({ children, params }: PageProps<{ id?: string }> & { children: ReactNode }) {
  return (
    <>
      <NotesApp selectedId={params?.id ?? null}>{children}</NotesApp>
      <Toaster />
    </>
  );
}
