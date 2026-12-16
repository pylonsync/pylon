import type { ReactNode } from "react";
import { AppShell } from "./app-shell";

// `(app)` is a route group: the parens segment is not part of any URL. This
// layout adds the navigation around every page of the app.
export default function AppLayout({ children }: { children: ReactNode }) {
  return <AppShell>{children}</AppShell>;
}
